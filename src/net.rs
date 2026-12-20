//! Talking to real mail servers: receiving over IMAP, sending over SMTP.
//! Everything runs on a background thread and reports back through a channel.

use crate::model::{Account, Delivery, Folder, Message};
use chrono::{Local, TimeZone};
use std::sync::mpsc::Sender;

pub enum NetResult {
    /// One step of a sync of the account `account` (its `account_id`; its place in the list,
    /// `sync.acct`, may have changed meanwhile: an account removed moves the ones after it up).
    Received { sync: InboxSync, account: String },
    Sent { id: u64, mail_id: Option<std::num::NonZeroU64> },
    SendFailed { id: u64, error: String, state: Delivery },
    Failed { what: String, error: String, id: Option<u64> },
    SignedIn(crate::oauth::LoginResult),
    SignInFailed(String),
    /// Queued changes were saved on the server.
    Synced,
    /// The full version of a message that was stored with its header only (or why it couldn't be had):
    /// message `id` (number `uid` in `folder` of account `acct`), asked for by that id.
    Full { acct: u32, uid: u32, folder: Folder, id: u64, message: Result<Box<Message>, String> },
    /// Copied people (DW) of the stored mail of the account `account` (its `account_id`), by
    /// folder with the folder's UIDVALIDITY when read: (folder, uidvalidity, uid, "a@x.pl, b@y.pl").
    Copies { acct: u32, account: String, found: Result<Vec<(Folder, u32, u32, String)>, String> },
    /// Gmail's rules of the account `email` read again after `change`. `done`: how many messages
    /// already in the mailbox changed and why changing them failed (the change itself was made),
    /// or why the change failed.
    Rules { email: String, change: RuleChange, done: Result<(usize, Option<String>), String>, list: Result<crate::google::RuleBook, String> },
}

/// What tells a mail account apart in results that come back later: its address, login and
/// server (two accounts may share an address).
pub fn account_id(a: &Account) -> String {
    let login = if a.imap_host.eq_ignore_ascii_case("imap.gmail.com") { a.username.to_ascii_lowercase() } else { a.username.clone() };
    serde_json::json!([a.email.to_ascii_lowercase(), login, a.imap_host.to_ascii_lowercase(), a.imap_port, a.google_sub]).to_string()
}

/// Persisted identity of the configuration that a queued message was prepared for.
/// Serialize each field separately, including the fields used by account_id, so a
/// delimiter in a username or display name cannot make two configurations equal.
pub fn submission_id(a: &Account) -> String {
    serde_json::json!([
        a.email, a.username, a.imap_host, a.imap_port,
        a.smtp_host, a.smtp_port, a.display_name, a.use_oauth,
        if a.use_oauth { a.oauth_client_id.trim() } else { "" },
        if a.use_oauth { &a.google_sub } else { "" },
    ]).to_string()
}

/// What to change in Gmail's rules before reading them again.
pub enum RuleChange {
    None,
    /// mail from these addresses goes to the bin from now on
    Block(Vec<String>),
    /// the rule with this id
    Delete(String),
    /// a new or changed rule from the editor
    Save(Box<crate::google::RuleForm>),
}

/// Changes Gmail's rules (if asked) and reads them again, on a background thread.
pub fn gmail_rules(acc: Account, change: RuleChange, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let done = guarded(|| match &change {
            RuleChange::None => Ok((0, None)),
            // one after another: Google trips over filters made at the same moment
            RuleChange::Block(addrs) => addrs.iter().try_for_each(|a| crate::google::block_sender(&acc, a)).map(|_| (0, None)),
            RuleChange::Delete(id) => crate::google::delete_rule(&acc, id).map(|_| (0, None)),
            RuleChange::Save(form) => crate::google::save_rule(&acc, form),
        });
        let list = guarded(|| crate::google::rules(&acc));
        let _ = tx.send(NetResult::Rules { email: acc.email.clone(), change, done, list });
        ctx.request_repaint();
    });
}

/// Runs a background job so that even an unexpected crash inside it comes back as an
/// error message instead of leaving the app waiting forever.
fn guarded<T>(job: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(job))
        .unwrap_or_else(|_| Err(t!("core.net.unexpected_sync").into_owned()))
}

/// What a connection waiting on an inbox tells the app: something changed there (the app then
/// checks the account in full), and the new mail this connection has read already, of the
/// inbox numbered `uidvalidity`.
pub struct Watched {
    pub uidvalidity: u32,
    pub new: Vec<Message>,
}

/// Watches the inbox on the server (IMAP IDLE): the server says at once when mail comes, the
/// new mail is read on this very connection and goes to `tx`, so the app shows it in about half
/// a second instead of when a full check has signed in. Runs on its own connection until
/// `stop` is set; reconnects after a failure. `live`: a connection is waiting right now (the
/// app's full check is then only a backup).
pub fn watch_inbox(account: Account, stop: std::sync::Arc<std::sync::atomic::AtomicBool>, live: std::sync::Arc<std::sync::atomic::AtomicBool>, tx: Sender<Watched>, ctx: eframe::egui::Context) {
    use std::sync::atomic::Ordering;
    std::thread::spawn(move || {
        let mut wait = 10u64;
        let mut beat = Heartbeat::new(true);
        // after a failure: what came while nothing was waiting is asked for once connected again
        let mut again = false;
        while !stop.load(Ordering::Relaxed) {
            let mut seen = Seen { again, ..Default::default() };
            match guarded(|| idle_round(&account, &stop, &live, &tx, &ctx, beat.noop, &mut seen)) {
                Ok(()) => {
                    wait = 10;
                    // shortcut: mail coming in the second between a planned reconnection's two
                    // connections is left to the next full check (up to 10 minutes while waiting
                    // works); telling the app here cost a full check of every account per reconnection
                    again = false;
                }
                Err(e) => {
                    live.store(false, Ordering::Relaxed);
                    again = true;
                    // the connection was dropped (not by us): the renewal interval adapts
                    if let Some(last) = seen.last {
                        beat.dropped(seen.longest, last.elapsed());
                    }
                    crate::diag::log(format!("watching the inbox: {e} (trying again in {wait} s; renewal every {} s now)", beat.noop.as_secs()));
                    for _ in 0..wait {
                        if stop.load(Ordering::Relaxed) {
                            return;
                        }
                        std::thread::sleep(std::time::Duration::from_secs(1));
                    }
                    wait = (wait * 2).min(300);
                }
            }
        }
    });
}

/// How often a waiting (IDLE) connection is renewed so that routers and servers keep it: the
/// rule common in desktop mail clients. It
/// starts at 10 minutes with IDLE (5 without); each time the connection is dropped by the other
/// side, the lower bound rises to the longest silence that worked, the upper bound falls to the
/// silence that broke it (at most 29 minutes), and the interval becomes their middle (≥ 50 s).
struct Heartbeat {
    lower: std::time::Duration,
    upper: std::time::Duration,
    noop: std::time::Duration,
}

impl Heartbeat {
    fn new(with_idle: bool) -> Self {
        Heartbeat {
            lower: std::time::Duration::ZERO,
            upper: std::time::Duration::from_secs(29 * 60),
            noop: std::time::Duration::from_secs(if with_idle { 10 * 60 } else { 5 * 60 }),
        }
    }

    /// The connection was dropped: `longest` the longest silence it had lived through, `silent`
    /// the silence since the server last answered.
    fn dropped(&mut self, longest: std::time::Duration, silent: std::time::Duration) {
        if longest > self.lower {
            self.lower = longest;
        }
        if silent < self.upper {
            self.upper = silent;
            if self.lower > self.upper {
                self.lower = self.upper;
            }
            self.noop = ((self.upper + self.lower) / 2).max(std::time::Duration::from_secs(50));
        }
    }
}

/// What a waiting connection went through: when the server last answered, and the longest
/// silence that ended well.
#[derive(Default)]
struct Seen {
    last: Option<std::time::Instant>,
    longest: std::time::Duration,
    /// (given) after a failure: what came while nothing was waiting is asked for once connected
    again: bool,
}

/// One connection waiting for new mail; ends after 25 minutes (a fresh one is opened then:
/// Google's sign-in lasts an hour). Each wait lasts `renew` (see `Heartbeat`).
fn idle_round(acc: &Account, stop: &std::sync::atomic::AtomicBool, live: &std::sync::atomic::AtomicBool, tx: &Sender<Watched>, ctx: &eframe::egui::Context, renew: std::time::Duration, seen: &mut Seen) -> Result<(), String> {
    use std::sync::atomic::Ordering;
    let mut s = open_session(acc)?;
    // only looked at (EXAMINE): waiting changes nothing on the server
    let mbox = s.examine("INBOX").map_err(|e| e.to_string())?;
    let uidvalidity = mbox.uid_validity.unwrap_or(0);
    // the number the next new message gets (a server that doesn't say: new mail is left to the full check)
    let mut next = mbox.uid_next;
    seen.last = Some(std::time::Instant::now());
    crate::diag::log("watching the inbox: waiting for new mail (IMAP IDLE)");
    let tell = |new: Vec<Message>| {
        let heard = tx.send(Watched { uidvalidity, new }).is_ok();
        ctx.request_repaint();
        heard
    };
    if seen.again {
        tell(Vec::new());
    }
    let started = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) && started.elapsed() < std::time::Duration::from_secs(25 * 60) {
        // the wait is renewed every `renew` (keeps the connection alive through routers)
        let began = std::time::Instant::now();
        // (counted as waiting only while the wait itself runs: not while reading or signing in again)
        let handle = s.idle().map_err(|e| e.to_string())?;
        live.store(true, Ordering::Relaxed);
        let outcome = handle.wait_with_timeout(renew);
        live.store(false, Ordering::Relaxed);
        let outcome = outcome.map_err(|e| e.to_string())?;
        seen.longest = seen.longest.max(began.elapsed());
        seen.last = Some(std::time::Instant::now());
        if let imap::extensions::idle::WaitOutcome::MailboxChanged = outcome {
            crate::diag::log("watching the inbox: the server reports a change");
            // new mail is read right here (no new sign-in, no look through the recent messages),
            // then the app is told: its full check follows and takes in what came during the read
            let t = std::time::Instant::now();
            let got = next.as_mut().map_or(Ok(Vec::new()), |n| read_new(&mut s, n));
            match &got {
                Ok(new) => crate::diag::took("watching the inbox: read on this connection", t, format!("{} new messages", new.len())),
                Err(e) => crate::diag::log(format!("watching the inbox: new mail not read on this connection: {e}")),
            }
            // (after a failed read a fresh connection; the wait itself went well, so its renewal interval stays)
            let failed = got.is_err();
            if !tell(got.unwrap_or_default()) || failed {
                break;
            }
        }
    }
    let _ = s.logout();
    Ok(())
}

/// The messages numbered `next` and up, read on a waiting connection; `next` moves past them.
fn read_new(s: &mut Session, next: &mut u32) -> Result<Vec<Message>, String> {
    // ("n:*" also names the newest message when its number is below n)
    let uids: Vec<u32> = s.uid_search(format!("UID {next}:*")).map_err(|e| e.to_string())?.into_iter().filter(|u| *u >= *next).collect();
    let Some(last) = uids.iter().max().copied() else { return Ok(Vec::new()) };
    let mut new = Vec::new();
    // (a burst, such as an import or another program moving mail in, is left to the full check)
    if uids.len() <= 50 {
        download(s, &uids, &mut new)?;
    }
    *next = last.saturating_add(1);
    Ok(new)
}

/// Test (`--idle-check` with IDLE_BACK=n): the newest `back` numbers of the inbox read the way
/// new mail is, on a connection that has just waited; the log gets the time it took.
pub fn idle_read_check(acc: &Account, back: u32) -> Result<usize, String> {
    let mut s = open_session(acc)?;
    let mbox = s.examine("INBOX").map_err(|e| e.to_string())?;
    let mut next = mbox.uid_next.ok_or("the server gives no next number")?.saturating_sub(back);
    s.idle().map_err(|e| e.to_string())?.wait_with_timeout(std::time::Duration::from_secs(2)).map_err(|e| e.to_string())?;
    let t = std::time::Instant::now();
    let new = read_new(&mut s, &mut next)?;
    crate::diag::took("watching the inbox: read on this connection", t, format!("{} new messages", new.len()));
    let _ = s.logout();
    Ok(new.len())
}

/// Google sign-in in the browser, on a background thread.
pub fn google_sign_in(client_id: String, client_secret: String, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let res = match crate::oauth::login(&client_id, &client_secret) {
            Ok(r) => NetResult::SignedIn(r),
            Err(e) => NetResult::SignInFailed(e),
        };
        let _ = tx.send(res);
        ctx.request_repaint();
    });
}

/// The same sign-in once more, adding `extra` (the chat, Gmail's rules) to what was allowed. It
/// must be the same Google account as the mail's: another one would take the mailbox over.
pub fn google_sign_in_more(client_id: String, client_secret: String, email: String, extra: &'static str, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let scopes = format!("{} {extra}", crate::oauth::SCOPES);
        let res = match crate::oauth::login_scopes(&client_id, &client_secret, &scopes) {
            Ok(r) if !email.is_empty() && !r.email.eq_ignore_ascii_case(&email) => {
                NetResult::SignInFailed(t!("core.net.wrong_google_account", got = r.email, email = email).into_owned())
            }
            // the new token replaces the mail one: without mail access (unticked on Google's page) it would cut the mail off
            Ok(r) if !r.scopes.split_whitespace().any(|s| s == "https://mail.google.com/") => {
                NetResult::SignInFailed(t!("core.net.google_access_unchecked").into_owned())
            }
            Ok(r) => NetResult::SignedIn(r),
            Err(e) => NetResult::SignInFailed(e),
        };
        let _ = tx.send(res);
        ctx.request_repaint();
    });
}

/// Downloads a picture linked from an email (at most 8 MB).
pub fn fetch_image(url: String, tx: Sender<(String, Option<std::sync::Arc<[u8]>>)>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let bytes = (|| -> Option<Vec<u8>> {
            let tls = native_tls::TlsConnector::new().ok()?;
            let agent = ureq::AgentBuilder::new()
                .tls_connector(std::sync::Arc::new(tls))
                .timeout(std::time::Duration::from_secs(20))
                .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) Poczta")
                .build();
            let resp = agent.get(&url).call().ok()?;
            let mut buf = Vec::new();
            use std::io::Read;
            resp.into_reader().take(8 * 1024 * 1024).read_to_end(&mut buf).ok()?;
            Some(buf)
        })();
        let _ = tx.send((url, bytes.map(std::sync::Arc::from)));
        ctx.request_repaint();
    });
}

/// The title of a web page, for a link pasted into a message (None: no page, no title, or a
/// sign-in page instead of the page itself).
pub fn page_title(url: &str) -> Option<String> {
    let tls = native_tls::TlsConnector::new().ok()?;
    let agent = ureq::AgentBuilder::new()
        .tls_connector(std::sync::Arc::new(tls))
        .timeout(std::time::Duration::from_secs(8))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/130.0 Safari/537.36 Edg/130.0")
        .build();
    let mut buf = Vec::new();
    use std::io::Read;
    agent.get(url).call().ok()?.into_reader().take(512 * 1024).read_to_end(&mut buf).ok()?;
    // shortcut: read as UTF-8 only (pages in windows-1250 lose Polish letters), add encoding_rs if seen
    title_of(&String::from_utf8_lossy(&buf))
}

fn title_of(page: &str) -> Option<String> {
    let lower = page.to_lowercase();
    let start = lower.find("<title")?;
    let start = start + lower[start..].find('>')? + 1;
    let end = start + lower[start..].find("</title")?;
    let raw = page.get(start..end)?;
    let mut t = String::new();
    let mut rest = raw;
    // the few character codes titles use (&amp;, &#39;, &#x2013; …)
    while let Some(i) = rest.find('&') {
        t.push_str(&rest[..i]);
        rest = &rest[i..];
        let Some(j) = rest.find(';').filter(|j| *j <= 10) else {
            t.push('&');
            rest = &rest[1..];
            continue;
        };
        let code = &rest[1..j];
        let c = match code {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            "nbsp" => Some(' '),
            _ => {
                let n = match code.strip_prefix("#x").or_else(|| code.strip_prefix("#X")) {
                    Some(h) => u32::from_str_radix(h, 16).ok(),
                    None => code.strip_prefix('#').and_then(|d| d.parse().ok()),
                };
                n.and_then(char::from_u32)
            }
        };
        match c {
            Some(c) => {
                t.push(c);
                rest = &rest[j + 1..];
            }
            None => {
                t.push('&');
                rest = &rest[1..];
            }
        }
    }
    t.push_str(rest);
    let t = t.split_whitespace().collect::<Vec<_>>().join(" ");
    let l = t.to_lowercase();
    const NOT_THE_PAGE: [&str; 9] = ["sign in", "log in", "login", "zaloguj", "logowanie", "just a moment", "access denied", "not found", "403"];
    (!t.is_empty() && !NOT_THE_PAGE.iter().any(|w| l.contains(w))).then_some(t)
}

fn oauth_token(acc: &Account) -> Result<String, String> {
    crate::oauth::access_token(&acc.oauth_client_id, &acc.oauth_client_secret, &acc.oauth_refresh_token)
}

pub struct Outgoing {
    pub id: u64,
    pub to: String,
    pub cc: String,
    pub subject: String,
    pub body: String,
    /// A formatted version (with the signature), and pictures it shows: (content id, file).
    pub html: Option<String>,
    pub inline: Vec<(String, String)>,
    /// files attached to the message
    pub files: Vec<String>,
}

impl Outgoing {
    /// A copy (tests).
    pub fn clone_for_test(&self) -> Self {
        Self { id: self.id, to: self.to.clone(), cc: self.cc.clone(), subject: self.subject.clone(), body: self.body.clone(), html: self.html.clone(), inline: self.inline.clone(), files: self.files.clone() }
    }
}

/// The type of a file, from its name (for attachments).
fn mime_of(name: &str) -> &'static str {
    match name.rsplit('.').next().unwrap_or("").to_lowercase().as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "bmp" => "image/bmp",
        "avif" => "image/avif",
        "tif" | "tiff" => "image/tiff",
        "txt" | "log" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "html" | "htm" => "text/html; charset=utf-8",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "rar" => "application/vnd.rar",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "xml" => "application/xml",
        "json" => "application/json",
        "eml" => "message/rfc822",
        "mp4" => "video/mp4",
        "mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    }
}

/// `known`: inbox messages the app already has (by server number), so recent ones that are
/// missing for any reason are fetched again.
/// `sent_state` / `sent_known`: the same for the folder of sent mail, synced right after.
#[allow(clippy::too_many_arguments)]
pub fn receive(
    account: Account,
    acct: u32,
    state: Option<SyncState>,
    known: std::collections::HashSet<u32>,
    others: Vec<(Folder, Option<SyncState>, std::collections::HashSet<u32>)>,
    tx: Sender<NetResult>,
    ctx: eframe::egui::Context,
) {
    std::thread::spawn(move || {
        // results go to the app batch by batch while the sync runs; the inbox first, then sent
        // mail, the bin and spam (also what was done on the phone or the web)
        // one connection for all the folders (opened again only after a folder failed)
        let mut conn: Option<Session> = None;
        let mut all = || -> Result<(), String> {
            fetch_inbox(&account, &mut conn, acct, "INBOX", Folder::Inbox, !others.is_empty(), state, &known, &tx, &ctx)?;
            let n = others.len();
            for (i, (f, st, kn)) in others.iter().enumerate() {
                let more = i + 1 < n;
                match special_mailbox(&account, *f) {
                    Some(name) => {
                        if let Err(e) = fetch_inbox(&account, &mut conn, acct, &name, *f, more, *st, kn, &tx, &ctx) {
                            // one folder failing doesn't stop the others (on a new connection);
                            // its name is looked up again next time (renamed on the server?)
                            conn = None;
                            forget_special_mailbox(&account, *f);
                            crate::diag::log(format!("sync of {:?} failed: {e}", f));
                            if !more {
                                return Err(e);
                            }
                        }
                    }
                    None => {
                        crate::diag::log(format!("no {:?} folder on the server", f));
                        let state = SyncState { complete: true, ..st.unwrap_or_default() };
                        let _ = tx.send(NetResult::Received {
                            account: account_id(&account),
                            sync: InboxSync {
                                acct,
                                folder: *f,
                                new: vec![],
                                flags: Default::default(),
                                labels: Default::default(),
                                window_from: None,
                                state,
                                full: false,
                                last: !more,
                            },
                        });
                        ctx.request_repaint();
                    }
                }
            }
            if let Some(mut s) = conn.take() {
                let _ = s.logout();
            }
            Ok(())
        };
        if let Err(e) = guarded(&mut all) {
            let _ = tx.send(NetResult::Failed { what: "Receiving mail".into(), error: e, id: None });
            ctx.request_repaint();
        }
    });
}

/// The original message exactly as the server keeps it (.eml), read-only: it stays unread.
pub fn fetch_raw(account: &Account, uid: u32) -> Result<Vec<u8>, String> {
    fetch_inbox_part(account, uid, "BODY.PEEK[]")
}

/// Only the header of a message in the inbox (who sent it and the server's checks), read-only.
pub fn fetch_header(account: &Account, uid: u32) -> Result<Vec<u8>, String> {
    fetch_inbox_part(account, uid, "BODY.PEEK[HEADER]")
}

fn fetch_inbox_part(account: &Account, uid: u32, part: &str) -> Result<Vec<u8>, String> {
    guarded(|| {
        let mut session = open_session(account)?;
        session.examine("INBOX").map_err(|e| e.to_string())?;
        let fetches = session.uid_fetch(uid.to_string(), format!("(UID {part})")).map_err(|e| e.to_string())?;
        let raw = fetches.iter().next().and_then(|f| f.body().or_else(|| f.header())).map(|b| b.to_vec()).ok_or_else(|| t!("core.net.message_gone").into_owned())?;
        drop(fetches);
        let _ = session.logout();
        Ok(raw)
    })
}

/// How a special folder is marked on the server, and its usual names.
fn special_names(f: Folder) -> (&'static str, &'static [&'static str]) {
    match f {
        Folder::Trash => ("\\Trash", &["[Gmail]/Kosz", "[Gmail]/Trash", "[Gmail]/Bin", "Trash", "Kosz", "Deleted Items", "Deleted"]),
        Folder::Junk => ("\\Junk", &["[Gmail]/Spam", "Spam", "Junk", "Junk E-mail"]),
        _ => ("\\Sent", &["[Gmail]/Sent Mail", "[Gmail]/Wys&AUI-ane", "Sent", "Sent Items", "Sent Messages", "Wys&AUI-ane"]),
    }
}

/// Folder names found per account and folder (also "none"); see `special_mailbox`.
static SPECIAL: std::sync::Mutex<std::collections::BTreeMap<String, Option<String>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

fn special_key(acc: &Account, f: Folder) -> String {
    format!("{}|{}|{}|{:?}", acc.username.trim(), acc.imap_host.trim(), acc.imap_port, f)
}

/// A folder name that no longer opens (renamed on the server): looked up again next time.
pub fn forget_special_mailbox(acc: &Account, f: Folder) {
    if let Ok(mut m) = SPECIAL.lock() {
        m.remove(&special_key(acc, f));
    }
}

/// The server's folder for sent mail, the bin or spam, as the server names it. Found once per
/// account and kept (it was a connection and a sign-in of its own on every sync).
pub fn special_mailbox(acc: &Account, f: Folder) -> Option<String> {
    let key = special_key(acc, f);
    if let Some(found) = SPECIAL.lock().ok().and_then(|m| m.get(&key).cloned()) {
        return found;
    }
    let token = if acc.use_oauth { oauth_token(acc).ok() } else { None };
    // (no connection: nothing kept, asked again next time)
    let mut c = crate::rawimap::RawImap::open(acc, token).ok()?;
    let (mark, names) = special_names(f);
    let name = c.special_folder(mark, names);
    c.logout();
    // (kept only when the server listed its folders)
    let name = name.ok()?;
    if let Ok(mut m) = SPECIAL.lock() {
        m.insert(key, name.clone());
    }
    name
}

/// Downloads the full text of messages first stored with their header only, one after another
/// on one connection (signing in to Gmail alone can take many seconds); one result per message.
/// `wanted`: (the app's id, the server's number) of each. `uidvalidity`: the folder's numbering
/// the numbers were saved under (0: unknown); under another a number may be another message's,
/// so nothing is fetched.
pub fn fetch_full(account: Account, acct: u32, wanted: Vec<(u64, u32)>, uidvalidity: u32, folder: Folder, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let session = guarded(|| {
            let mailbox = if folder == Folder::Inbox { "INBOX".to_string() } else { special_mailbox(&account, folder).ok_or_else(|| t!("core.net.folder_missing").into_owned())? };
            let mut session = open_session(&account)?;
            let mbox = session.examine(&mailbox).map_err(|e| e.to_string())?;
            if uidvalidity == 0 || mbox.uid_validity != Some(uidvalidity) {
                return Err(t!("core.net.message_gone").into_owned());
            }
            Ok(session)
        });
        if session.is_ok() {
            crate::diag::took("full text: connect + sign in + open folder", t, format!("{} message(s)", wanted.len()));
        }
        let mut session = session;
        for (id, uid) in wanted {
            let t = std::time::Instant::now();
            let mut broken = None;
            let res = match session.as_mut() {
                Err(e) => Err(e.clone()),
                // (outer error: a panic; inner: the server's or the connection's answer)
                Ok(s) => match guarded(|| Ok(s.uid_fetch(uid.to_string(), "(UID BODY.PEEK[] FLAGS)"))) {
                    // the server refused this one message (NO / BAD): the connection still serves the rest
                    Ok(Err(e @ (imap::Error::No(_) | imap::Error::Bad(_)))) => Err(e.to_string()),
                    // (a connection that failed once isn't asked again: the rest fail at once)
                    Err(e) => {
                        broken = Some(e.clone());
                        Err(e)
                    }
                    Ok(Err(e)) => {
                        broken = Some(e.to_string());
                        Err(e.to_string())
                    }
                    Ok(Ok(fetches)) => guarded(|| {
                        // (the server may slip in news of other messages before the answer)
                        let mine: Vec<_> = fetches.iter().filter(|f| f.uid == Some(uid)).collect();
                        let f = mine.iter().find(|f| f.body().is_some()).or(mine.first()).ok_or_else(|| t!("core.net.message_gone").into_owned())?;
                        let raw = f.body().ok_or_else(|| t!("core.net.empty_reply").into_owned())?;
                        let (seen, flagged) = flag_pair(f);
                        crate::diag::took("full text: downloaded", t, format!("{} KB", raw.len() / 1024));
                        parse(raw, seen, flagged).ok_or_else(|| t!("core.net.unreadable_message").into_owned())
                    }),
                },
            };
            if let Some(e) = broken {
                session = Err(e);
            }
            let _ = tx.send(NetResult::Full { acct, uid, folder, id, message: res.map(Box::new) });
            ctx.request_repaint();
        }
        if let Ok(mut s) = session {
            let _ = s.logout();
        }
    });
}

pub fn send(account: Account, mail: Message, reader: crate::db::TextReader, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let id = mail.id;
        let mut state = Delivery::Failed;
        let res = match guarded(|| {
            let body = if mail.on_disk {
                reader.text(id).ok_or_else(|| t!("core.outbox.unreadable").into_owned())?
            } else { mail.body };
            let html = if mail.html_path.is_empty() { None } else {
                Some(std::fs::read_to_string(mail.html_path).map_err(|e| e.to_string())?)
            };
            smtp_send(&account, &Outgoing {
                id, to: mail.to, cc: mail.cc, subject: mail.subject, body, html,
                inline: mail.inline, files: mail.attachment_files,
            }, &mut state)
        }) {
            Ok(mail_id) => NetResult::Sent { id, mail_id },
            Err(error) => NetResult::SendFailed { id, error, state },
        };
        let _ = tx.send(res);
        ctx.request_repaint();
    });
}

type Session = imap::Session<native_tls::TlsStream<std::net::TcpStream>>;

/// Opens a network connection to the server quickly: IPv4 addresses first (a slow IPv6
/// route can otherwise cost many seconds), each try with a short time limit.
pub fn fast_tcp(host: &str, port: u16) -> Result<std::net::TcpStream, String> {
    use std::net::ToSocketAddrs;
    let t = std::time::Instant::now();
    let mut addrs: Vec<std::net::SocketAddr> = (host, port).to_socket_addrs().map_err(|e| e.to_string())?.collect();
    addrs.sort_by_key(|a| if a.is_ipv4() { 0 } else { 1 });
    crate::diag::took("    look up address", t, format!("{} addresses", addrs.len()));
    let t = std::time::Instant::now();
    let mut last_err = String::from(t!("core.net.no_address"));
    for a in addrs {
        match std::net::TcpStream::connect_timeout(&a, std::time::Duration::from_secs(4)) {
            Ok(s) => {
                let _ = s.set_nodelay(true);
                let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(120)));
                // a connection that died without a word (the laptop slept, the network changed) is
                // noticed within a minute (30 s of silence, then Windows' 10 probes 3 s apart)
                // instead of at the next renewal of the wait for new mail
                let alive = socket2::TcpKeepalive::new().with_time(std::time::Duration::from_secs(30)).with_interval(std::time::Duration::from_secs(3));
                if let Err(e) = socket2::SockRef::from(&s).set_tcp_keepalive(&alive) {
                    crate::diag::log(format!("    keep-alive not set: {e}"));
                }
                crate::diag::took("    network connection", t, a.to_string());
                return Ok(s);
            }
            Err(e) => last_err = format!("{a}: {e}"),
        }
    }
    Err(last_err)
}

fn open_session(acc: &Account) -> Result<Session, String> {
    let host = acc.imap_host.trim();
    let tls = native_tls::TlsConnector::builder()
        .build()
        .map_err(|e| e.to_string())?;
    let mut client = if acc.imap_port == 993 {
        let tcp = fast_tcp(host, acc.imap_port)?;
        let t = std::time::Instant::now();
        let stream = tls.connect(host, tcp).map_err(|e| e.to_string())?;
        crate::diag::took("    encryption (TLS)", t, "");
        let mut c = imap::Client::new(stream);
        c.read_greeting().map_err(|e| e.to_string())?;
        c
    } else {
        imap::connect_starttls((host, acc.imap_port), host, &tls).map_err(|e| e.to_string())?
    };
    let _ = &mut client;
    let t = std::time::Instant::now();
    let session = if acc.use_oauth {
        let auth = crate::oauth::XOAuth2 {
            user: acc.username.trim().to_string(),
            token: oauth_token(acc)?,
        };
        client.authenticate("XOAUTH2", &auth).map_err(|e| {
            // (a kept token the server no longer takes: a fresh one next time)
            crate::oauth::forget_tokens();
            e.0.to_string()
        })
    } else {
        client.login(acc.username.trim(), &acc.password).map_err(|e| e.0.to_string())
    };
    crate::diag::took("    sign in", t, "");
    session
}

/// A change made in the app that also has to happen on the mail server.
#[derive(Clone, Debug)]
pub enum Op {
    /// Add (`true`) or remove a Gmail label.
    Label { uid: u32, label: String, add: bool },
    /// Move to the server's Trash.
    Trash { uid: u32 },
    /// Move to the server's Spam folder.
    Junk { uid: u32 },
    /// Take out of the inbox (Gmail keeps it under "All mail").
    Archive { uid: u32 },
    Seen { uid: u32, on: bool },
    Flagged { uid: u32, on: bool },
    /// Delete for good (from the bin or spam).
    Expunge { uid: u32 },
    /// Back into the inbox (from the bin or spam).
    ToInbox { uid: u32 },
}

/// Quotes a label for an IMAP command, with non-English letters in IMAP's encoding.
fn quote_label(label: &str) -> String {
    let enc = encode_mutf7(label);
    format!("\"{}\"", enc.replace('\\', "\\\\").replace('"', "\\\""))
}

/// A UID is scoped to the folder and its numbering at the time of the action.
pub type FolderOp = (Folder, u32, Op);

fn selected_validity(lines: &[String]) -> Option<u32> {
    lines.iter().find_map(|line| {
        let mut words = line.split_ascii_whitespace();
        if words.next()? != "*" || !words.next()?.eq_ignore_ascii_case("OK")
            || !words.next()?.eq_ignore_ascii_case("[UIDVALIDITY") { return None; }
        words.next()?.strip_suffix(']')?.parse().ok().filter(|&v| v != 0)
    })
}

pub fn run_ops(account: Account, ops: Vec<FolderOp>, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let res = guarded(|| -> Result<usize, String> {
            let token = if account.use_oauth { Some(oauth_token(&account)?) } else { None };
            let mut c = crate::rawimap::RawImap::open(&account, token)?;
            let mut trash: Option<Option<String>> = None;
            let mut junk: Option<Option<String>> = None;
            let mut failed = 0;
            let expunge = |c: &mut crate::rawimap::RawImap, uid: u32| {
                c.cmd(&format!("UID EXPUNGE {uid}")).is_ok()
            };
            // changes to inbox messages first, then those in the other folders, each in its own
            let mut inbox = Vec::new();
            let mut others: Vec<(Folder, Vec<(u32, Op)>)> = Vec::new();
            for (f, validity, op) in ops {
                if f == Folder::Inbox { inbox.push((validity, op)); }
                else if let Some(g) = others.iter_mut().find(|x| x.0 == f) { g.1.push((validity, op)); }
                else { others.push((f, vec![(validity, op)])); }
            }
            let mut groups = Vec::new();
            if !inbox.is_empty() {
                groups.push(("INBOX".into(), inbox));
            }
            for (f, list) in others {
                let (mark, names) = special_names(f);
                match c.special_folder(mark, names).ok().flatten() {
                    Some(name) => groups.push((name, list)),
                    None => failed += list.len(),
                }
            }
            for (mailbox, ops) in groups {
            let Some(current) = c.cmd(&format!("SELECT {}", crate::rawimap::RawImap::quote(&mailbox))).ok()
                .and_then(|lines| selected_validity(&lines)) else {
                failed += ops.len();
                continue;
            };
            for (expected, op) in ops {
                if expected != current { failed += 1; continue; }
                let ok = match op {
                    Op::Expunge { uid } => c.cmd(&format!("UID STORE {uid} +FLAGS (\\Deleted)")).is_ok() && expunge(&mut c, uid),
                    Op::ToInbox { uid } => {
                        c.cmd(&format!("UID MOVE {uid} INBOX")).is_ok()
                            || (c.cmd(&format!("UID COPY {uid} INBOX")).is_ok()
                                && c.cmd(&format!("UID STORE {uid} +FLAGS (\\Deleted)")).is_ok()
                                && expunge(&mut c, uid))
                    }
                    Op::Label { uid, label, add } => c
                        .cmd(&format!("UID STORE {uid} {}X-GM-LABELS ({})", if add { "+" } else { "-" }, quote_label(&label)))
                        .is_ok(),
                    Op::Seen { uid, on } => c
                        .cmd(&format!("UID STORE {uid} {}FLAGS (\\Seen)", if on { "+" } else { "-" }))
                        .is_ok(),
                    Op::Flagged { uid, on } => c
                        .cmd(&format!("UID STORE {uid} {}FLAGS (\\Flagged)", if on { "+" } else { "-" }))
                        .is_ok(),
                    Op::Archive { uid } => c.cmd(&format!("UID STORE {uid} +FLAGS (\\Deleted)")).is_ok() && expunge(&mut c, uid),
                    Op::Trash { uid } | Op::Junk { uid } => {
                        let is_trash = matches!(op, Op::Trash { .. });
                        let slot = if is_trash { &mut trash } else { &mut junk };
                        if slot.is_none() {
                            *slot = Some(if is_trash {
                                c.special_folder("\\Trash", &["[Gmail]/Kosz", "[Gmail]/Trash", "Trash", "Kosz", "Deleted Items", "Deleted"]).ok().flatten()
                            } else {
                                c.special_folder("\\Junk", &["[Gmail]/Spam", "Spam", "Junk", "Junk E-mail"]).ok().flatten()
                            });
                        }
                        match slot.clone().flatten() {
                            Some(folder) => {
                                let q = crate::rawimap::RawImap::quote(&folder);
                                c.cmd(&format!("UID MOVE {uid} {q}")).is_ok()
                                    || (c.cmd(&format!("UID COPY {uid} {q}")).is_ok()
                                        && c.cmd(&format!("UID STORE {uid} +FLAGS (\\Deleted)")).is_ok()
                                        && expunge(&mut c, uid))
                            }
                            None => false,
                        }
                    }
                };
                if !ok {
                    failed += 1;
                }
            }
            }
            c.logout();
            Ok(failed)
        });
        let msg = match res {
            Ok(0) => NetResult::Synced,
            Ok(n) => NetResult::Failed { what: "Synchronizacja".into(), error: crate::i18n::plural("core.net.changes_not_saved", n), id: None },
            Err(e) => NetResult::Failed { what: "Synchronizacja".into(), error: e, id: None },
        };
        let _ = tx.send(msg);
        ctx.request_repaint();
    });
}

/// IMAP's "modified UTF-7" for non-English letters in folder and label names.
pub fn encode_mutf7(s: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut pending: Vec<u16> = Vec::new();
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if pending.is_empty() {
            return;
        }
        let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
        let b64 = base64::engine::general_purpose::STANDARD_NO_PAD.encode(bytes).replace('/', ",");
        out.push('&');
        out.push_str(&b64);
        out.push('-');
        pending.clear();
    };
    for c in s.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut pending, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

/// Where the last sync of the inbox got to, so the next one only downloads what is new.
#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct SyncState {
    /// Changes when the server renumbers the inbox; then everything is fetched again.
    pub uidvalidity: u32,
    /// The highest message number already downloaded.
    pub last_uid: u32,
    /// The lowest message number already downloaded (older mail is fetched in batches).
    pub oldest_uid: u32,
    /// The whole inbox is on this computer.
    pub complete: bool,
}

/// What one step of a sync brought back. A sync sends several of these: first the new mail
/// and the current state of recent messages, then batches of older mail.
pub struct InboxSync {
    /// Which mail account (0: the main one).
    pub acct: u32,
    /// Which folder this is about (the inbox, or sent mail).
    pub folder: Folder,
    /// Messages not seen before.
    pub new: Vec<Message>,
    /// Current read / flagged state of the recent inbox messages (by server number).
    pub flags: std::collections::HashMap<u32, (bool, bool)>,
    /// Current Gmail labels of the recent inbox messages (empty if not Gmail).
    pub labels: std::collections::HashMap<u32, Vec<String>>,
    /// Lowest server number covered by `flags`; messages from there on that the server
    /// no longer lists were deleted or archived elsewhere.
    pub window_from: Option<u32>,
    pub state: SyncState,
    /// True when this was the first (full) download.
    pub full: bool,
    /// The last step of this sync.
    pub last: bool,
}

/// How many of the newest inbox messages are checked for read / flag / tag changes.
const WINDOW: u32 = 300;
/// How many messages the very first sync downloads before showing anything.
const FIRST: u32 = 100;
/// Messages bigger than this are first stored with their header only; the rest comes when
/// the message is opened (it is usually big because of attachments).
const BIG: u32 = 512 * 1024;
/// One sync keeps downloading older mail for at most this long, then continues next time.
const BUDGET: std::time::Duration = std::time::Duration::from_secs(20 * 60);

fn flag_pair(f: &imap::types::Fetch) -> (bool, bool) {
    let seen = f.flags().iter().any(|fl| matches!(fl, imap::types::Flag::Seen));
    let flagged = f.flags().iter().any(|fl| matches!(fl, imap::types::Flag::Flagged));
    (seen, flagged)
}

/// Downloads the given messages, in groups of 50: small ones in full, big ones header only.
fn download(session: &mut Session, uids: &[u32], into: &mut Vec<Message>) -> Result<(), String> {
    for chunk in uids.chunks(50) {
        let set = chunk.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
        // sizes first: a tiny request
        let t = std::time::Instant::now();
        let sizes = session.uid_fetch(&set, "(UID RFC822.SIZE)").map_err(|e| e.to_string())?;
        let mut small = Vec::new();
        let mut big = Vec::new();
        let mut small_bytes = 0usize;
        for f in sizes.iter() {
            if let Some(u) = f.uid {
                let size = f.size.unwrap_or(0);
                if size > BIG {
                    big.push(u);
                } else {
                    small.push(u);
                    small_bytes += size as usize;
                }
            }
        }
        drop(sizes);
        crate::diag::took("  sizes", t, format!("{} messages ({} small, {} big)", chunk.len(), small.len(), big.len()));
        if !small.is_empty() {
            let set = small.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
            let t = std::time::Instant::now();
            let fetches = session.uid_fetch(set, "(UID BODY.PEEK[] FLAGS)").map_err(|e| e.to_string())?;
            let secs = t.elapsed().as_secs_f64().max(0.001);
            crate::diag::took(
                "  download",
                t,
                format!("{} messages, {}, {:.0} KB/s", small.len(), crate::diag::kb(small_bytes), small_bytes as f64 / 1024.0 / secs),
            );
            let t = std::time::Instant::now();
            for f in fetches.iter() {
                let Some(raw) = f.body() else { continue };
                let (seen, flagged) = flag_pair(f);
                if let Some(mut m) = parse(raw, seen, flagged) {
                    m.uid = f.uid;
                    into.push(m);
                }
            }
            crate::diag::took("  read + store pictures/attachments", t, format!("{} messages", small.len()));
        }
        if !big.is_empty() {
            let set = big.iter().map(|u| u.to_string()).collect::<Vec<_>>().join(",");
            let t = std::time::Instant::now();
            let fetches = session.uid_fetch(set, "(UID BODY.PEEK[HEADER] FLAGS)").map_err(|e| e.to_string())?;
            crate::diag::took("  headers of big messages", t, format!("{}", big.len()));
            for f in fetches.iter() {
                let Some(raw) = f.header() else { continue };
                let (seen, flagged) = flag_pair(f);
                if let Some(mut m) = parse(raw, seen, flagged) {
                    m.uid = f.uid;
                    m.partial = true;
                    m.body = String::new();
                    into.push(m);
                }
            }
        }
    }
    Ok(())
}

/// Speed test for diagnostics: downloads the newest `n` inbox messages exactly as a sync
/// does, but read-only (the inbox is opened for reading, nothing is marked or changed and
/// nothing is added to the mailbox). Every step goes to the diagnostics log.
/// Read-only: date, sender and subject of one inbox message as the server has it (diagnostics).
pub fn peek_header(acc: &Account, uid: u32) -> Result<String, String> {
    let mut session = open_session(acc)?;
    session.examine("INBOX").map_err(|e| e.to_string())?;
    let f = session.uid_fetch(uid.to_string(), "(UID FLAGS BODY.PEEK[HEADER.FIELDS (DATE FROM SUBJECT MESSAGE-ID)])").map_err(|e| e.to_string())?;
    let mut out: String = f.iter().map(|x| format!("{:?}
{}", x.flags(), String::from_utf8_lossy(x.header().unwrap_or_default()))).collect();
    drop(f);
    let mut got = Vec::new();
    download(&mut session, &[uid], &mut got)?;
    out += &format!("
read by the app: {} message(s); {:?}", got.len(), got.first().map(|m| (m.read, m.date, m.partial, m.body.len())));
    let sz = session.uid_fetch(uid.to_string(), "(RFC822.SIZE)").map_err(|e| e.to_string())?;
    out += &format!("
size {:?}", sz.iter().next().and_then(|x| x.size));
    drop(sz);
    let _ = session.logout();
    Ok(out)
}

pub fn benchmark(acc: &Account, n: u32) -> Result<(), String> {
    let started = std::time::Instant::now();
    crate::diag::log(format!("── speed test: newest {n} messages, read-only"));
    let t = std::time::Instant::now();
    let mut session = open_session(acc)?;
    crate::diag::took("connect + sign in", t, &acc.imap_host);
    let t = std::time::Instant::now();
    let mbox = session.examine("INBOX").map_err(|e| e.to_string())?;
    crate::diag::took("open inbox (read-only)", t, format!("{} messages on the server", mbox.exists));
    let start = mbox.exists.saturating_sub(n - 1).max(1);
    let t = std::time::Instant::now();
    let summary = session.fetch(format!("{}:{}", start, mbox.exists), "(UID FLAGS)").map_err(|e| e.to_string())?;
    let mut uids: Vec<u32> = summary.iter().filter_map(|f| f.uid).collect();
    let unread_uids: Vec<u32> = summary.iter().filter(|f| !flag_pair(f).0).filter_map(|f| f.uid).collect();
    let server_unread = unread_uids.len();
    if !unread_uids.is_empty() {
        crate::diag::log(format!("unread on the server: {unread_uids:?}"));
    }
    drop(summary);
    crate::diag::took("summary", t, format!("{} messages, {server_unread} unread on the server", uids.len()));
    uids.sort_unstable_by(|a, b| b.cmp(a));
    let _ = session.logout();
    let mut msgs = Vec::new();
    let t = std::time::Instant::now();
    let parts: Vec<Vec<u32>> = uids.chunks(PART).map(|c| c.to_vec()).collect();
    parallel_download(acc, "INBOX", mbox.uid_validity.unwrap_or(0), parts, WORKERS, true, |_, m| {
        msgs.extend(m);
        true
    })?;
    crate::diag::took(
        &format!("download all over {WORKERS} connections"),
        t,
        format!("{} messages, {} unread as read by the app", msgs.len(), msgs.iter().filter(|m| !m.read).count()),
    );
    let mut labels = Labels { acc, conn: None, broken: false };
    let t = std::time::Instant::now();
    labels.label(&mut msgs);
    crate::diag::took("tags", t, if labels.broken { "not available" } else { "" });
    if let Some(c) = labels.conn.take() {
        c.logout();
    }
    crate::diag::took("── speed test finished", started, format!("{} messages", msgs.len()));
    Ok(())
}

/// How many connections download older mail at the same time (Gmail allows up to 15).
const WORKERS: usize = 4;
/// Size of one piece of work for a download connection.
const PART: usize = 50;

/// Downloads the given batches over `workers` connections at once. `on_batch` gets each
/// finished batch (its index and messages) on the calling thread; returning false stops.
/// `strict`: any batch that fails makes the whole download fail (nothing may go missing).
fn parallel_download(
    acc: &Account,
    mailbox: &str,
    validity: u32,
    batches: Vec<Vec<u32>>,
    workers: usize,
    strict: bool,
    mut on_batch: impl FnMut(usize, Vec<Message>) -> bool,
) -> Result<(), String> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex};
    let total = batches.len();
    let queue: Arc<Mutex<std::collections::VecDeque<(usize, Vec<u32>)>>> =
        Arc::new(Mutex::new(batches.into_iter().enumerate().collect()));
    let stop = Arc::new(AtomicBool::new(false));
    let (rtx, rrx) = std::sync::mpsc::channel::<(usize, Result<Vec<Message>, String>)>();
    let n = workers.min(total).max(1);
    for w in 0..n {
        let (queue, stop, rtx, acc, mailbox) = (queue.clone(), stop.clone(), rtx.clone(), acc.clone(), mailbox.to_string());
        std::thread::spawn(move || {
            let t = std::time::Instant::now();
            let mut session = match open_session(&acc).and_then(|mut s| {
                let selected = s.examine(&mailbox).map_err(|e| e.to_string())?;
                if validity == 0 || selected.uid_validity != Some(validity) { return Err("UIDVALIDITY changed".into()); }
                Ok(s)
            }) {
                Ok(s) => s,
                Err(e) => {
                    let _ = rtx.send((usize::MAX, Err(e)));
                    return;
                }
            };
            crate::diag::took(&format!("  connection {} ready", w + 1), t, "");
            while !stop.load(Ordering::Relaxed) {
                let Some((i, uids)) = queue.lock().ok().and_then(|mut q| q.pop_front()) else { break };
                let mut msgs = Vec::with_capacity(uids.len());
                let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| download(&mut session, &uids, &mut msgs)))
                    .unwrap_or_else(|_| Err(t!("core.net.unexpected").into_owned()));
                let failed = r.is_err();
                let _ = rtx.send((i, r.map(|_| msgs)));
                if failed {
                    break;
                }
            }
            let _ = session.logout();
        });
    }
    drop(rtx);
    let mut done = 0;
    let mut first_error: Option<String> = None;
    while done < total {
        let Ok((i, r)) = rrx.recv() else { break };
        match r {
            Ok(msgs) => {
                done += 1;
                if !on_batch(i, msgs) {
                    stop.store(true, Ordering::Relaxed);
                    break;
                }
            }
            Err(e) => {
                crate::diag::log(format!("  a download connection failed: {e}"));
                first_error.get_or_insert(e);
                // the other connections carry on with the remaining batches
            }
        }
    }
    stop.store(true, Ordering::Relaxed);
    match (done, first_error) {
        (0, Some(e)) if total > 0 => Err(e),
        (_, Some(e)) if strict => Err(e),
        (d, None) if strict && d < total => Err(t!("core.net.download_interrupted").into_owned()),
        _ => Ok(()),
    }
}

/// Gmail labels over our own small connection, opened once per sync and reused.
struct Labels<'a> {
    acc: &'a Account,
    conn: Option<crate::rawimap::RawImap>,
    broken: bool,
}

impl<'a> Labels<'a> {
    fn get(&mut self, lo: u32, hi: u32) -> std::collections::HashMap<u32, Vec<String>> {
        if self.broken {
            return Default::default();
        }
        if self.conn.is_none() {
            let token = if self.acc.use_oauth { oauth_token(self.acc).ok() } else { None };
            match crate::rawimap::RawImap::open(self.acc, token).and_then(|mut c| c.cmd("EXAMINE INBOX").map(|_| c)) {
                Ok(c) => self.conn = Some(c),
                Err(_) => {
                    self.broken = true;
                    return Default::default();
                }
            }
        }
        let c = self.conn.as_mut().unwrap();
        match c.cmd(&format!("UID FETCH {lo}:{hi} (UID X-GM-LABELS)")) {
            Ok(lines) => parse_gm_labels(lines.join("\r\n").as_bytes()),
            Err(_) => {
                // not Gmail, or the connection dropped: carry on without tags
                self.broken = true;
                Default::default()
            }
        }
    }

    fn label(&mut self, msgs: &mut [Message]) -> std::collections::HashMap<u32, Vec<String>> {
        let lo = msgs.iter().filter_map(|m| m.uid).min();
        let hi = msgs.iter().filter_map(|m| m.uid).max();
        let (Some(lo), Some(hi)) = (lo, hi) else { return Default::default() };
        let map = self.get(lo, hi);
        for m in msgs.iter_mut() {
            if let Some(u) = m.uid {
                m.labels = map.get(&u).cloned().unwrap_or_default();
            }
        }
        map
    }
}

/// Syncs one folder of the server (the inbox, or sent mail): new messages and read / flag
/// changes first, then older mail until the whole folder is here. `more_after`: another folder
/// is synced right after this one, so this one's last step isn't the end of the sync.
#[allow(clippy::too_many_arguments)]
fn fetch_inbox(
    acc: &Account,
    conn: &mut Option<Session>,
    acct: u32,
    mailbox: &str,
    folder: Folder,
    more_after: bool,
    state: Option<SyncState>,
    known: &std::collections::HashSet<u32>,
    tx: &Sender<NetResult>,
    ctx: &eframe::egui::Context,
) -> Result<(), String> {
    let started = std::time::Instant::now();
    crate::diag::log(format!("── sync started: {}", if folder == Folder::Sent { "sent mail" } else { "inbox" }));
    let session = match conn {
        Some(s) => s,
        None => {
            let t = std::time::Instant::now();
            let s = open_session(acc)?;
            crate::diag::took("connect + sign in", t, &acc.imap_host);
            conn.insert(s)
        }
    };
    let t = std::time::Instant::now();
    let mbox = if folder == Folder::Inbox { session.select(mailbox) } else { session.examine(mailbox) }.map_err(|e| e.to_string())?;
    crate::diag::took("open folder", t, format!("{} messages on the server", mbox.exists));
    let uidvalidity = mbox.uid_validity.unwrap_or(0);
    let incremental = state.filter(|s| s.uidvalidity == uidvalidity && s.last_uid > 0 && uidvalidity != 0);
    // Gmail labels are read for Gmail's inbox only (other servers: no connection asked in vain)
    let mut labels = Labels { acc, conn: None, broken: folder != Folder::Inbox || !acc.imap_host.to_lowercase().contains("gmail") };
    let send = |mut s: InboxSync| {
        if more_after {
            s.last = false;
        }
        let _ = tx.send(NetResult::Received { sync: s, account: account_id(acc) });
        ctx.request_repaint();
    };
    let mut first = InboxSync {
        acct,
        folder,
        new: Vec::new(),
        flags: Default::default(),
        labels: Default::default(),
        window_from: None,
        state: match incremental {
            Some(s) => s,
            None => SyncState { uidvalidity, ..Default::default() },
        },
        full: incremental.is_none(),
        last: false,
    };
    if mbox.exists == 0 {
        first.state.complete = true;
        first.last = true;
        send(first);
        return Ok(());
    }
    // 1. Small summary of the newest messages: their numbers and read / flag state.
    let start = mbox.exists.saturating_sub(WINDOW - 1).max(1);
    let t = std::time::Instant::now();
    let summary = session.fetch(format!("{}:{}", start, mbox.exists), "(UID FLAGS)").map_err(|e| e.to_string())?;
    crate::diag::took("summary of recent messages (read/flag state)", t, format!("{}", summary.len()));
    for f in summary.iter() {
        if let Some(u) = f.uid {
            first.flags.insert(u, flag_pair(f));
        }
    }
    drop(summary);
    first.window_from = first.flags.keys().min().copied();
    // 2. What is new (or the newest ones the very first time).
    let wanted: Vec<u32> = match incremental {
        Some(s) => {
            let w: Vec<u32> = first.flags.keys().copied().filter(|u| *u > s.last_uid || !known.contains(u)).collect();
            let missing = w.iter().filter(|u| **u <= s.last_uid).count();
            if missing > 0 {
                crate::diag::log(format!("{missing} recent messages were missing here: fetching them again"));
            }
            w
        }
        None => {
            let mut all: Vec<u32> = first.flags.keys().copied().collect();
            all.sort_unstable();
            all.into_iter().rev().take(FIRST as usize).collect()
        }
    };
    let t = std::time::Instant::now();
    if incremental.is_none() && wanted.len() > PART {
        // the very first time: several connections at once
        let parts: Vec<Vec<u32>> = wanted.chunks(PART / 2).map(|c| c.to_vec()).collect();
        parallel_download(acc, mailbox, uidvalidity, parts, WORKERS, true, |_, msgs| {
            first.new.extend(msgs);
            true
        })?;
    } else {
        download(session, &wanted, &mut first.new)?;
    }
    crate::diag::took(if incremental.is_some() { "new mail" } else { "first download" }, t, format!("{} messages", wanted.len()));
    first.state.last_uid = first.flags.keys().copied().max().unwrap_or(0).max(first.state.last_uid);
    if first.state.oldest_uid == 0 {
        // not known yet (e.g. after an update): continue from the newest
        first.state.oldest_uid = wanted.iter().copied().min().unwrap_or(first.state.last_uid + 1);
    }
    let mut state = first.state;
    let done = state.complete || state.oldest_uid <= 1;
    if done {
        first.state.complete = true;
    }
    // New mail goes to the app at once; Gmail's labels (asked on a connection of their own,
    // about a second) follow as a step of their own, with the same read / flag state.
    let window = match (first.flags.keys().min().copied(), first.flags.keys().max().copied()) {
        (Some(lo), Some(hi)) if !labels.broken => Some((lo, hi)),
        _ => None,
    };
    first.last = done && window.is_none();
    let (flags, first_state) = (if window.is_some() { first.flags.clone() } else { Default::default() }, first.state);
    send(first);
    if let Some((lo, hi)) = window {
        let t = std::time::Instant::now();
        let map = labels.get(lo, hi);
        crate::diag::took("tags (Gmail labels)", t, format!("{} messages with tags", map.values().filter(|v| !v.is_empty()).count()));
        send(InboxSync { acct, folder, new: vec![], flags, labels: map, window_from: None, state: first_state, full: false, last: done });
    }
    if done {
        return Ok(());
    }

    // 3. Older mail, batch after batch on the same connection, until the whole inbox is here.
    let t = std::time::Instant::now();
    let mut older: Vec<u32> = session
        .uid_search(format!("UID 1:{}", state.oldest_uid - 1))
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|u| *u < state.oldest_uid)
        .collect();
    older.sort_unstable_by(|a, b| b.cmp(a)); // newest first
    crate::diag::took("list of older mail", t, format!("{} messages still to download", older.len()));
    // the main connection isn't needed while the parallel connections download (it would
    // time out meanwhile: the next folder opens a new one)
    let _ = session.logout();
    *conn = None;
    if older.is_empty() {
        state.complete = true;
        send(InboxSync { acct, folder, new: vec![], flags: Default::default(), labels: Default::default(), window_from: None, state, full: false, last: true });
    } else {
        // Batches of 50, newest first, downloaded by several connections at once. The saved
        // position only moves past batches that are complete with everything newer than them,
        // so an interrupted sync continues without gaps.
        let batches: Vec<Vec<u32>> = older.chunks(PART).map(|c| c.to_vec()).collect();
        let total = batches.len();
        let mut finished = vec![false; total];
        let mut prefix = 0usize;
        let mut got = 0usize;
        let t = std::time::Instant::now();
        parallel_download(acc, mailbox, uidvalidity, batches.clone(), WORKERS, false, |i, mut msgs| {
            let t2 = std::time::Instant::now();
            labels.label(&mut msgs);
            crate::diag::took("  tags", t2, "");
            got += msgs.len();
            finished[i] = true;
            while prefix < total && finished[prefix] {
                state.oldest_uid = batches[prefix].iter().copied().min().unwrap_or(state.oldest_uid);
                prefix += 1;
            }
            state.complete = prefix == total;
            let out_of_time = started.elapsed() > BUDGET;
            let last = state.complete || out_of_time;
            crate::diag::log(format!(
                "older mail: {} of {} downloaded ({:.0} messages/s)",
                got,
                older.len(),
                got as f64 / t.elapsed().as_secs_f64().max(0.001)
            ));
            send(InboxSync { acct, folder, new: msgs, flags: Default::default(), labels: Default::default(), window_from: None, state, full: false, last });
            !last
        })?;
        if !state.complete && started.elapsed() <= BUDGET {
            // stopped early (e.g. a connection dropped): tell the app this sync is over
            send(InboxSync { acct, folder, new: vec![], flags: Default::default(), labels: Default::default(), window_from: None, state, full: false, last: true });
        }
    }
    if let Some(c) = labels.conn.take() {
        c.logout();
    }
    crate::diag::took("── sync finished", started, "");
    Ok(())
}
/// Reads Gmail's answer to `FETCH … (X-GM-LABELS)`: message number → its own labels.
/// Gmail's built-in labels (\Inbox, \Important, …) are left out.
pub fn parse_gm_labels(raw: &[u8]) -> std::collections::HashMap<u32, Vec<String>> {
    let text = String::from_utf8_lossy(raw);
    let mut out = std::collections::HashMap::new();
    for line in text.split("\r\n") {
        let Some(rest) = line.trim_start().strip_prefix("* ") else { continue };
        let Some((num, after)) = rest.split_once(' ') else { continue };
        let Ok(num) = num.parse::<u32>() else { continue };
        let Some(i) = after.find("X-GM-LABELS (") else { continue };
        let mut chars = after[i + 13..].chars().peekable();
        let mut labels = Vec::new();
        loop {
            match chars.peek() {
                None | Some(')') => break,
                Some(' ') => {
                    chars.next();
                }
                Some('"') => {
                    chars.next();
                    let mut s = String::new();
                    while let Some(c) = chars.next() {
                        match c {
                            '\\' => {
                                if let Some(n) = chars.next() {
                                    s.push(n);
                                }
                            }
                            '"' => break,
                            c => s.push(c),
                        }
                    }
                    labels.push(s);
                }
                Some(_) => {
                    let mut s = String::new();
                    while let Some(&c) = chars.peek() {
                        if c == ' ' || c == ')' {
                            break;
                        }
                        s.push(c);
                        chars.next();
                    }
                    labels.push(s);
                }
            }
        }
        let labels: Vec<String> = labels
            .into_iter()
            .filter(|l| !l.starts_with('\\') && !l.is_empty())
            .map(|l| decode_mutf7(&l))
            .collect();
        // Key by the message's server ID (UID) when the answer has it, otherwise by its position.
        let uid = after.match_indices("UID ").find_map(|(i, _)| {
            let prev = after[..i].chars().last();
            if prev.is_some_and(|c| c != ' ' && c != '(') {
                return None;
            }
            after[i + 4..].split(|c: char| !c.is_ascii_digit()).next().and_then(|d| d.parse::<u32>().ok())
        });
        out.insert(uid.unwrap_or(num), labels);
    }
    out
}

/// IMAP folder and label names write non-English letters in "modified UTF-7", e.g.
/// "Wymaga dzia&AUI-ania" → "Wymaga działania".
pub fn decode_mutf7(s: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        let Some(end) = after.find('-') else {
            out.push_str(&rest[i..]);
            return out;
        };
        let chunk = &after[..end];
        if chunk.is_empty() {
            out.push('&');
        } else {
            let b64 = chunk.replace(',', "/");
            match base64::engine::general_purpose::STANDARD_NO_PAD.decode(b64.trim_end_matches('=')) {
                Ok(bytes) => {
                    let units: Vec<u16> = bytes.chunks_exact(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect();
                    out.push_str(&String::from_utf16_lossy(&units));
                }
                Err(_) => {
                    out.push('&');
                    out.push_str(chunk);
                    out.push('-');
                }
            }
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// "Anna Nowak <a@x.pl>, b@y.pl": the people of a To / Cc header (names without the marks that
/// would split the list: it is read back by splitting at commas).
fn addresses(list: Option<mail_parser::AddressList>) -> String {
    list.map(|a| {
        a.mailboxes()
            .filter_map(|x| {
                let addr = x.address()?;
                let name: String = x.name().unwrap_or("").chars().filter(|c| !",;\"<>".contains(*c)).collect();
                Some(mailbox_text(&name, addr))
            })
            .collect::<Vec<_>>()
            .join(", ")
    })
    .unwrap_or_default()
}

/// Once per account, for mail stored before the app kept copied people (DW): the Cc line of
/// every message in its folders, read without changing anything on the server.
pub fn fill_copies(account: Account, acct: u32, tx: Sender<NetResult>, ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let found = guarded(|| {
            let mut session = open_session(&account)?;
            let mut found = Vec::new();
            for f in [Folder::Inbox, Folder::Sent, Folder::Trash, Folder::Junk] {
                // (the special folders are known after the first sync, which runs before this)
                let Some(name) = (if f == Folder::Inbox { Some("INBOX".into()) } else { special_mailbox(&account, f) }) else { continue };
                let mbox = session.examine(&name).map_err(|e| e.to_string())?;
                let validity = mbox.uid_validity.unwrap_or(0);
                let fetches = session.uid_fetch("1:*", "(UID BODY.PEEK[HEADER.FIELDS (CC)])").map_err(|e| e.to_string())?;
                for x in fetches.iter() {
                    let (Some(uid), Some(h)) = (x.uid, x.header()) else { continue };
                    let cc = mail_parser::MessageParser::default().parse(h).map(|m| addresses(m.cc())).unwrap_or_default();
                    if !cc.is_empty() {
                        found.push((f, validity, uid, cc));
                    }
                }
            }
            let _ = session.logout();
            Ok(found)
        });
        crate::diag::took("copied people (DW) read", t, format!("{}: {}", account.email, found.as_ref().map(|f| format!("{} messages with DW", f.len())).unwrap_or_else(|e| e.clone())));
        let _ = tx.send(NetResult::Copies { acct, account: account_id(&account), found });
        ctx.request_repaint();
    });
}

/// The pictures an email's HTML shows ("cid:…" as a picture's src, not a link, a data- attribute
/// or a style, which are left listed), each id whole and as written, with the prefixes
/// htmlview::prepare replaces exactly (the app's own drawing is laxer, so a picture this misses
/// only stays listed).
fn shown_cids(html: &str) -> std::collections::HashSet<&str> {
    let mut ids = std::collections::HashSet::new();
    for prefix in ["cid:", "CID:", "Cid:"] {
        for (i, _) in html.match_indices(prefix) {
            let before = html[..i].trim_end_matches(|c: char| c == '"' || c == '\'' || c.is_ascii_whitespace()).as_bytes();
            let n = before.len();
            let src = n >= 4 && before[n - 4..].eq_ignore_ascii_case(b"src=") && (n == 4 || before[n - 5].is_ascii_whitespace());
            if !src {
                continue;
            }
            let rest = &html[i + 4..];
            // (an id runs to a quote, bracket or space within a few hundred bytes: a longer run is
            // no picture, and stopping there keeps a hostile email from costing time or memory)
            if let Some(end) = rest.bytes().take(300).position(|b| matches!(b, b'"' | b'\'' | b')' | b'>' | b'<') || b.is_ascii_whitespace()).filter(|&e| e > 0) {
                ids.insert(&rest[..end]);
            }
        }
    }
    ids
}

/// Takes off a saved message's attachment lists the pictures its text shows, as `parse` now does
/// (messages saved before it listed them); true if any went.
pub fn hide_shown_pictures(html_path: &str, inline: &[(String, String)], names: &mut Vec<String>, files: &mut Vec<String>) -> bool {
    // an inline picture and an attachment with the same bytes share the file name (cache_put)
    let stem = |f: &str| std::path::Path::new(f).file_stem().map(|s| s.to_os_string());
    if html_path.is_empty() || !files.iter().any(|f| inline.iter().any(|(_, p)| stem(p) == stem(f))) {
        return false;
    }
    let Ok(html) = std::fs::read_to_string(html_path) else { return false };
    let cids = shown_cids(&html);
    let mut shown: Vec<_> = inline.iter().filter(|(cid, _)| cids.contains(cid.as_str())).filter_map(|(_, p)| stem(p)).collect();
    let before = names.len();
    let mut i = 0;
    while i < files.len().min(names.len()) {
        // each picture shown takes off one entry: a second file with the same bytes was attached on its own
        match stem(&files[i]).and_then(|s| shown.iter().position(|x| *x == s)) {
            Some(k) => {
                shown.swap_remove(k);
                names.remove(i);
                files.remove(i);
            }
            None => i += 1,
        }
    }
    names.len() != before
}

fn identity(bytes: &[u8]) -> Option<std::num::NonZeroU64> {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(bytes);
    std::num::NonZeroU64::new(u64::from_le_bytes(digest[..8].try_into().unwrap()))
}

pub fn parse(raw: &[u8], seen: bool, flagged: bool) -> Option<Message> {
    let msg = mail_parser::MessageParser::default().parse(raw)?;
    let (from_name, from_addr) = msg
        .from()
        .and_then(|a| a.first())
        .map(|a| {
            let addr = a.address().unwrap_or("").to_string();
            let name = a.name().map(|n| n.to_string()).unwrap_or_else(|| addr.clone());
            (name, addr)
        })
        .unwrap_or_else(|| ("(unknown sender)".into(), String::new()));
    let (to, cc) = (addresses(msg.to()), addresses(msg.cc()));
    let date = msg
        .date()
        .and_then(|d| Local.timestamp_opt(d.to_timestamp(), 0).single())
        .map(|d| d.naive_local())
        .unwrap_or_else(|| Local::now().naive_local());
    let body = msg
        .body_text(0)
        .map(|b| b.to_string())
        .unwrap_or_default();
    // Pictures inside the email (referenced from the HTML as "cid:…").
    let mut inline = Vec::new();
    // An attached message has its own CID namespace, even if IDs collide.
    for part in msg.root().parts() {
        let Some(cid) = part.content_id() else { continue };
        let Some(ct) = part.content_type() else { continue };
        if !ct.ctype().eq_ignore_ascii_case("image") {
            continue;
        }
        let ext = ct.subtype().unwrap_or("img").to_lowercase();
        let path = crate::model::cache_put(&part.decoded(), &ext);
        inline.push((cid.trim_matches(['<', '>']).to_string(), path));
    }
    let html = msg.body_html(0).filter(|h| h.contains('<'));
    let shown = html.as_deref().map(shown_cids).unwrap_or_default();
    let html_path = html.as_deref().map(|h| crate::model::cache_put(h.as_bytes(), "html")).unwrap_or_default();
    // Attachments: the name for the list, and the file itself in the cache so it can be opened or saved.
    let mut attachments = Vec::new();
    let mut attachment_files = Vec::new();
    // (a picture Apple Mail puts between the texts, with no id for the HTML to show it by, is
    // body media to mail-parser, not an attachment: listed here, or the email shows nothing of it;
    // root(): the parts of a forwarded .eml stay inside it; a big message's header alone has an
    // empty one, not a file)
    for p in msg.root().parts().filter(|p| p.is_attachment() || (p.role() == mail_parser::PartRole::MediaBody && !p.raw_body().is_empty())) {
        // leave out the pictures that are shown inside the email: unnamed ones, and named ones the
        // text points at (Outlook names its logos and signature icons image001.png …)
        if let Some(cid) = p.content_id() {
            let image = p.content_type().is_some_and(|ct| ct.ctype().eq_ignore_ascii_case("image"));
            if p.attachment_name().is_none() || (image && shown.contains(cid.trim_matches(['<', '>']))) {
                continue;
            }
        }
        // an invitation's calendar file often comes without a name (as another form of the text)
        let calendar = p.content_type().is_some_and(|ct| matches!((ct.ctype().to_ascii_lowercase().as_str(), ct.subtype().unwrap_or("").to_ascii_lowercase().as_str()), ("text", "calendar") | ("application", "ics")));
        let name = p
            .attachment_name()
            .map(|n| n.to_string())
            .unwrap_or_else(|| if calendar { "invite.ics".into() } else if p.is_message() { t!("core.net.message_file").into_owned() } else { t!("misc.chat.attachment").into_owned() });
        let ext = if calendar {
            "ics".into()
        } else {
            std::path::Path::new(&name).extension().and_then(|e| e.to_str()).map(|e| e.to_lowercase()).unwrap_or_else(|| "bin".into())
        };
        let bytes = if p.is_message() { std::borrow::Cow::Borrowed(p.raw_body()) } else { p.decoded() };
        attachment_files.push(crate::model::cache_put(&bytes, &ext));
        attachments.push(name);
    }
    Some(Message {
        id: 0,
        folder: Folder::Inbox,
        account: 0,
        from_name,
        from_addr,
        to,
        cc,
        subject: msg.subject().unwrap_or("(no subject)").to_string(),
        body,
        date,
        read: seen,
        flagged,
        attachments,
        sample: false,
        html_path,
        inline,
        attachment_files,
        labels: vec![],
        uid: None,
        body_path: String::new(),
        partial: false,
        snippet: String::new(),
        on_disk: false,
        ai: false,
        ai_editable: false,
        auth: crate::phish::auth_results(raw),
        wire_id: identity(raw),
        mail_id: msg.message_id().filter(|s| !s.is_empty()).and_then(|s| identity(s.as_bytes())),
    })
}

/// Keep the envelope, warnings and template substitutions on the same address list.
pub fn recipient_mailboxes(list: &str) -> Result<Vec<lettre::message::Mailbox>, String> {
    let (mut quoted, mut escaped, mut angle) = (false, false, false);
    list.split(|ch| {
        if escaped {
            escaped = false;
        } else {
            match ch {
                '\\' if quoted => escaped = true,
                '"' => quoted = !quoted,
                '<' if !quoted => angle = true,
                '>' if !quoted => angle = false,
                ',' | ';' if !quoted && !angle => return true,
                _ => {}
            }
        }
        false
    }).map(str::trim).filter(|s| !s.is_empty())
      .map(|r| r.parse().map_err(|e| format!("\"{r}\": {e}"))).collect()
}

#[test]
fn one_contact_cannot_expand_to_multiple_addresses() {
    for sep in [",", ";"] {
        assert!(recipient_mailboxes(&mailbox_text("Name", &format!("a@example.org{sep}b@example.org"))).is_err());
    }
}

/// A recipient field entry with its display name quoted when required.
pub fn mailbox_text(name: &str, email: &str) -> String {
    let email = email.trim();
    mailbox(name, email).map_or_else(|_| {
        // Never feed an invalid contact back into the list parser as multiple recipients.
        if email.contains([',', ';']) { "<invalid>".to_owned() } else { email.to_owned() }
    }, |address| address.to_string())
}

fn mailbox(name: &str, email: &str) -> Result<lettre::message::Mailbox, lettre::address::AddressError> {
    let name = name.trim();
    let name = (!name.is_empty() && !name.eq_ignore_ascii_case(email))
        .then(|| name.chars().filter(|ch| !ch.is_control()).collect());
    Ok(lettre::message::Mailbox::new(name, email.parse()?))
}

/// The email as it goes out: plain text, or plain text plus a formatted version with its pictures.
pub fn build_email(acc: &Account, m: &Outgoing) -> Result<lettre::Message, String> {
    use lettre::message::header::ContentType;
    use lettre::message::{Attachment, MultiPart, SinglePart};
    let mut b = lettre::Message::builder()
        .from(mailbox(&acc.display_name, acc.email.trim()).map_err(|e| t!("core.net.your_address", e = e).into_owned())?)
        .subject(m.subject.clone());
    let mut any = false;
    for r in recipient_mailboxes(&m.to)? {
        b = b.to(r);
        any = true;
    }
    for r in recipient_mailboxes(&m.cc)? {
        b = b.cc(r);
    }
    if !any {
        return Err(t!("core.net.add_recipient").into_owned());
    }
    // an answer to an invitation (the app's own: plain text and its calendar file): the calendar
    // part goes beside the text, marked as an answer, where calendar programs look (RFC 6047)
    if let [f] = m.files.as_slice() {
        let reply = Some(f).filter(|f| m.html.is_none() && f.ends_with(".ics")).and_then(|f| std::fs::read_to_string(f).ok()).filter(|t| t.contains("\r\nPRODID:-//Poczta//") && t.contains("\r\nMETHOD:REPLY\r\n"));
        if let Some(ics) = reply {
            let ct = ContentType::parse("text/calendar; method=REPLY; charset=utf-8").map_err(|e| e.to_string())?;
            return b.multipart(MultiPart::alternative().singlepart(SinglePart::plain(m.body.clone())).singlepart(SinglePart::builder().header(ct).body(ics))).map_err(|e| e.to_string());
        }
    }
    // the message itself (plain, or formatted with its pictures)
    let content: MultiPart = match &m.html {
        None => MultiPart::mixed().singlepart(SinglePart::plain(m.body.clone())),
        Some(html) => {
            let mut related = MultiPart::related().singlepart(SinglePart::html(html.clone()));
            for (cid, file) in &m.inline {
                let bytes = std::fs::read(file).map_err(|e| t!("core.net.attachment_unreadable", file = file, e = e).into_owned())?;
                let kind = mime_of(file);
                let kind = if kind.starts_with("image/") { kind } else { "application/octet-stream" };
                let ct = ContentType::parse(kind).map_err(|e| e.to_string())?;
                related = related.singlepart(Attachment::new_inline(cid.clone()).body(bytes, ct));
            }
            MultiPart::alternative().singlepart(SinglePart::plain(m.body.clone())).multipart(related)
        }
    };
    if m.files.is_empty() {
        if m.html.is_none() {
            return b.header(ContentType::TEXT_PLAIN).body(m.body.clone()).map_err(|e| e.to_string());
        }
        return b.multipart(content).map_err(|e| e.to_string());
    }
    // attached files after the message
    let mut mixed = if m.html.is_none() { MultiPart::mixed().singlepart(SinglePart::plain(m.body.clone())) } else { MultiPart::mixed().multipart(content) };
    let mut total = 0u64;
    for f in &m.files {
        let bytes = std::fs::read(f).map_err(|e| t!("core.net.attachment_unreadable", file = f, e = e).into_owned())?;
        total += bytes.len() as u64;
        if total > 25 * 1024 * 1024 {
            return Err(t!("compose.error.too_big", size = format!("{} MiB", total.div_ceil(1024 * 1024))).into_owned());
        }
        let name = std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "plik".into());
        let ct = ContentType::parse(mime_of(&name)).map_err(|e| e.to_string())?;
        mixed = mixed.singlepart(Attachment::new(name).body(bytes, ct));
    }
    b.multipart(mixed).map_err(|e| e.to_string())
}

fn smtp_failure(error: &lettre::transport::smtp::Error, submitting: bool, now: i64) -> Delivery {
    use std::error::Error as _;
    let handshake = error.source().and_then(|e| e.downcast_ref::<native_tls::HandshakeError<std::net::TcpStream>>());
    if let Some(native_tls::HandshakeError::Failure(cause)) = handshake {
        // Schannel erases io::ErrorKind in native-tls. Allow only its explicit EOF
        // and Windows transport failures before submission, never certificate errors.
        let reason = cause.to_string();
        if !submitting && (reason == "unexpected EOF during handshake"
            || [10053, 10054, 10060].iter().any(|code| reason.ends_with(&format!("(os error {code})")))) {
            return Delivery::Waiting(now + 60_000);
        }
    }
    let handshake_failed = matches!(handshake, Some(native_tls::HandshakeError::Failure(_)));
    if error.is_permanent() || error.is_client() || (!submitting && (error.is_tls() || handshake_failed)) {
        Delivery::Failed
    } else if error.is_transient() || !submitting {
        Delivery::Waiting(now + 60_000)
    } else {
        Delivery::Review
    }
}

fn connect_implicit_smtp(
    host: &str,
    port: u16,
    timeout: std::time::Duration,
    hello: lettre::transport::smtp::extension::ClientId,
    tls: lettre::transport::smtp::client::TlsParameters,
    state: &mut Delivery,
) -> Result<lettre::transport::smtp::client::SmtpConnection, String> {
    use lettre::transport::smtp::client::SmtpConnection;
    use std::sync::{mpsc, Mutex};
    // lettre sets socket timeouts after the implicit TLS handshake. If setup outlives
    // our deadline, it can return a connection but never gets credentials or the mail.
    // Keep at most one unfinished handshake per endpoint.
    static CONNECTING: Mutex<Vec<(String, u16)>> = Mutex::new(Vec::new());
    let endpoint = (host.to_ascii_lowercase(), port);
    {
        let mut connecting = CONNECTING.lock().unwrap_or_else(|e| e.into_inner());
        if connecting.contains(&endpoint) {
            *state = Delivery::Waiting(chrono::Utc::now().timestamp_millis() + 60_000);
            return Err(t!("core.outbox.retry_later").into_owned());
        }
        connecting.push(endpoint.clone());
    }
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::spawn(move || {
        let result = SmtpConnection::connect((endpoint.0.as_str(), port), Some(timeout), &hello, Some(&tls), None);
        CONNECTING.lock().unwrap_or_else(|e| e.into_inner()).retain(|a| a != &endpoint);
        let _ = tx.send(result);
    });
    match rx.recv_timeout(timeout) {
        Ok(Ok(connection)) => Ok(connection),
        Ok(Err(err)) => {
            *state = smtp_failure(&err, false, chrono::Utc::now().timestamp_millis());
            Err(err.to_string())
        }
        Err(err) => {
            *state = Delivery::Waiting(chrono::Utc::now().timestamp_millis() + 60_000);
            Err(err.to_string())
        }
    }
}

fn smtp_send(acc: &Account, m: &Outgoing, state: &mut Delivery) -> Result<Option<std::num::NonZeroU64>, String> {
    use lettre::transport::smtp::{
        authentication::{Credentials, Mechanism, DEFAULT_MECHANISMS},
        client::{SmtpConnection, TlsParameters},
        extension::ClientId,
    };
    let mut email = build_email(acc, m)?;
    let id = format!("{:016x}{:016x}@poczta.invalid", getrandom::u64().map_err(|e| e.to_string())?,
        getrandom::u64().map_err(|e| e.to_string())?);
    email.headers_mut().set(lettre::message::header::MessageId::from(format!("<{id}>")));
    let host = acc.smtp_host.trim();
    if host.is_empty() || acc.smtp_port == 0 {
        return Err(t!("core.sync.configure_first").into_owned());
    }
    let (secret, mechanisms) = if acc.use_oauth {
        let token = crate::oauth::access_token_for_submission(
            &acc.oauth_client_id, &acc.oauth_client_secret, &acc.oauth_refresh_token,
        ).map_err(|(message, retry)| {
            if retry {
                *state = Delivery::Waiting(chrono::Utc::now().timestamp_millis() + 60_000);
            }
            message
        })?;
        (token, &[Mechanism::Xoauth2][..])
    } else {
        (acc.password.clone(), DEFAULT_MECHANISMS)
    };
    let tls = TlsParameters::new(host.to_owned()).map_err(|e| e.to_string())?;
    let hello = ClientId::default();
    let timeout = std::time::Duration::from_secs(60);
    let before_submission = |state: &mut Delivery, e: lettre::transport::smtp::Error| {
        *state = smtp_failure(&e, false, chrono::Utc::now().timestamp_millis());
        e.to_string()
    };
    // Keep the original implicit TLS / required STARTTLS behavior, including certificate
    // and hostname validation. Use the same connection for setup and submission.
    let mut conn = if acc.smtp_port == 465 {
        connect_implicit_smtp(host, acc.smtp_port, timeout, hello, tls, state)?
    } else {
        let mut connection = SmtpConnection::connect((host, acc.smtp_port), Some(timeout), &hello, None, None)
            .map_err(|e| before_submission(state, e))?;
        connection.starttls(&tls, &hello).map_err(|e| before_submission(state, e))?;
        connection
    };
    let credentials = Credentials::new(acc.username.trim().to_owned(), secret);
    let response = conn.auth(mechanisms, &credentials).map_err(|e| {
        if acc.use_oauth {
            crate::oauth::forget_tokens();
        }
        before_submission(state, e)
    })?;
    if !response.has_code(235) {
        return Err(format!("SMTP AUTH: {}", response.code()));
    }
    let wire = email.formatted();
    *state = Delivery::Review;
    let response = conn.send(email.envelope(), &wire).map_err(|e| {
        *state = smtp_failure(&e, true, chrono::Utc::now().timestamp_millis());
        e.to_string()
    })?;
    // An unexpected intermediate reply does not confirm that DATA was accepted.
    if !response.has_code(250) {
        return Err(format!("SMTP DATA: {}", response.code()));
    }
    Ok(identity(id.as_bytes()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn nested_mail_cannot_supply_inline_images_to_the_parent() {
        for cid in ["chart", "CHART"] {
            let raw = format!("From: sender@example.org\nMIME-Version: 1.0\nContent-Type: multipart/mixed; boundary=b\n\n--b\nContent-Type: text/html\n\n<img src=\"cid:chart\">\n--b\nContent-Type: image/png\nContent-ID: <chart>\n\nvisible\n--b\nContent-Type: message/rfc822\nContent-Disposition: attachment; filename=hidden.eml\n\nFrom: other@example.org\nContent-Type: image/png\nContent-ID: <{cid}>\n\nprivate\n--b--\n").replace('\n', "\r\n");
            let parsed = mail_parser::MessageParser::default().parse(raw.as_bytes()).unwrap();
            assert_eq!(parsed.messages().len(), 2);
            let m = super::parse(raw.as_bytes(), false, false).unwrap();
            assert_eq!(m.inline.len(), 1);
            assert_eq!(std::fs::read_to_string(&m.inline[0].1).unwrap().trim(), "visible");
        }
    }

    #[test]
    fn inline_images_have_image_mime_types() {
        let account = super::Account { email: "sender@example.org".into(), ..Default::default() };
        let inline = ["avif", "bmp", "tiff"].into_iter().map(|ext|
            (ext.to_string(), crate::model::cache_put_checked(b"test image", ext).unwrap())).collect();
        let mail = super::Outgoing {
            id: 1, to: "recipient@example.org".into(), cc: String::new(), subject: "Images".into(),
            body: String::new(), html: Some("<p>Images</p>".into()), inline, files: vec![],
        };
        let wire = String::from_utf8(super::build_email(&account, &mail).unwrap().formatted()).unwrap();
        for ext in ["avif", "bmp", "tiff"] {
            assert!(wire.contains(&format!("Content-Type: image/{ext}")));
        }
    }

    #[test]
    fn recipient_list_keeps_quoted_names_and_external_domains() {
        let wire = b"From: a@example.org\r\nMessage-ID: <1234@poczta.invalid>\r\n\r\nHello";
        assert_eq!(super::parse(wire, false, false).unwrap().mail_id, super::identity(b"1234@poczta.invalid"));
        let list = super::recipient_mailboxes(r#""Studio 24\"" <a@outside.test>, "Doe, Jane" <b@inside.test>; c@inside.test"#).unwrap();
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].email.domain(), "outside.test");
        assert_eq!(list[1].email.user(), "b");
        assert!(super::recipient_mailboxes("invalid; a@inside.test").is_err());
    }

    #[test]
    fn disconnected_implicit_tls_retries_before_submission() {
        use super::{connect_implicit_smtp, Delivery};
        use lettre::transport::smtp::{client::TlsParameters, extension::ClientId};
        use std::{io::Read, net::{Ipv4Addr, TcpListener}, time::Duration};
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            socket.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
            let _ = socket.read(&mut [0; 8192]);
        });
        let mut state = Delivery::Failed;
        let result = connect_implicit_smtp("127.0.0.1", port, Duration::from_secs(5), ClientId::default(),
            TlsParameters::new("localhost".into()).unwrap(), &mut state);
        server.join().unwrap();
        assert!(result.is_err());
        assert!(matches!(state, Delivery::Waiting(_)), "{:?}", result.err());
    }

    #[test]
    fn stalled_implicit_tls_releases_submission_worker() {
        use super::{connect_implicit_smtp, Delivery};
        use lettre::transport::smtp::{client::TlsParameters, extension::ClientId};
        use std::{net::{Ipv4Addr, TcpListener}, sync::mpsc, time::Duration};

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (release, stalled) = mpsc::channel();
        let server = std::thread::spawn(move || {
            let _socket = listener.accept().unwrap();
            let _ = stalled.recv_timeout(Duration::from_secs(5));
        });
        let mut state = Delivery::Failed;
        let result = connect_implicit_smtp(
            "127.0.0.1", port, Duration::from_millis(250), ClientId::default(),
            TlsParameters::new("localhost".into()).unwrap(), &mut state,
        );
        let _ = release.send(());
        server.join().unwrap();
        assert!(result.is_err());
        assert!(matches!(state, Delivery::Waiting(_)));
    }

    #[test]
    fn smtp_retries_a_failed_setup_but_not_a_lost_submission_confirmation() {
        use super::{smtp_failure, Delivery};
        use lettre::transport::smtp::{client::SmtpConnection, extension::ClientId};
        use std::io::{BufRead, BufReader, Write};
        use std::net::{Ipv4Addr, TcpListener};
        use std::time::Duration;

        let timeout = Some(Duration::from_secs(5));
        let now = 123;
        // A loopback server whose connection closes without a greeting. No email was offered.
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || drop(listener.accept().unwrap()));
        let err = SmtpConnection::connect(addr, timeout, &ClientId::default(), None, None).err().unwrap();
        server.join().unwrap();
        assert_eq!(smtp_failure(&err, false, now), Delivery::Waiting(now + 60_000));

        // Exercise the real lettre submit path with and without a final reply after DATA.
        for (reply, expected) in [
            ("", Delivery::Review),
            ("451 Try again later\r\n", Delivery::Waiting(now + 60_000)),
            ("550 Rejected\r\n", Delivery::Failed),
        ] {
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
            let addr = listener.local_addr().unwrap();
            let server = std::thread::spawn(move || {
                let (stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(timeout).unwrap();
                let mut stream = BufReader::new(stream);
                stream.get_mut().write_all(b"220 localhost\r\n").unwrap();
                let mut line = String::new();
                for (command, reply) in [
                    ("EHLO", "250 localhost\r\n"),
                    ("MAIL FROM:", "250 Sender OK\r\n"),
                    ("RCPT TO:", "250 Recipient OK\r\n"),
                    ("DATA", "354 End with a dot\r\n"),
                ] {
                    line.clear();
                    stream.read_line(&mut line).unwrap();
                    assert!(line.starts_with(command), "{line}");
                    stream.get_mut().write_all(reply.as_bytes()).unwrap();
                }
                loop {
                    line.clear();
                    assert!(stream.read_line(&mut line).unwrap() > 0);
                    if line == ".\r\n" { break; }
                }
                stream.get_mut().write_all(reply.as_bytes()).unwrap();
            });
            let email = lettre::Message::builder()
                .from("me@example.com".parse().unwrap())
                .to("you@example.com".parse().unwrap())
                .body(String::from("Body"))
                .unwrap();
            let mut conn = SmtpConnection::connect(addr, timeout, &ClientId::default(), None, None).unwrap();
            let err = conn.send(email.envelope(), &email.formatted()).unwrap_err();
            server.join().unwrap();
            assert_eq!(smtp_failure(&err, true, now), expected);
        }
    }

    #[test]
    fn queued_submission_identity_includes_transport_but_excludes_secrets() {
        use super::{submission_id, Account};
        let account = Account {
            display_name: "Sender".into(),
            email: "sender@example.com".into(),
            username: "sender".into(),
            smtp_host: "smtp.example.com".into(),
            smtp_port: 465,
            ..Default::default()
        };
        let id = submission_id(&account);
        let mut edited = account.clone();
        edited.email.push('x');
        assert_ne!(super::account_id(&edited), super::account_id(&account));
        edited.email.pop();
        edited.use_oauth = !account.use_oauth;
        assert_eq!(super::account_id(&edited), super::account_id(&account));
        let mut changed = account.clone();
        changed.password = "replacement".into();
        changed.oauth_refresh_token = "new-token".into();
        changed.oauth_client_secret = "new-client-secret".into();
        assert_eq!(submission_id(&changed), id);
        let mut google = Account { use_oauth: true, google_sub: "first".into(), ..account.clone() };
        let first = submission_id(&google);
        google.oauth_refresh_token = "renewed".into();
        assert_eq!(submission_id(&google), first);
        google.google_sub = "second".into();
        assert_ne!(submission_id(&google), first);
        for changed in [
            Account { username: "other".into(), ..account.clone() },
            Account { smtp_host: "relay.example.com".into(), ..account.clone() },
            Account { smtp_port: 587, ..account.clone() },
            Account { display_name: "Other".into(), ..account.clone() },
            Account { use_oauth: !account.use_oauth, ..account.clone() },
        ] {
            assert_ne!(submission_id(&changed), id);
        }
    }

    #[test]
    fn select_requires_a_valid_uid_epoch() {
        assert_eq!(super::selected_validity(&["* OK [UIDVALIDITY 45] current".into()]), Some(45));
        assert_eq!(super::selected_validity(&["* OK [UIDNEXT 12]".into()]), None);
        assert_eq!(super::selected_validity(&["* OK [UIDVALIDITY 0]".into()]), None);
    }

    #[test]
    fn copied_people_are_read() {
        let raw = b"From: A <a@x.pl>\r\nTo: b@x.pl\r\nCc: \"Lis, Ewa\" <c@x.pl>,\r\n =?UTF-8?Q?D=C5=BA?= <d@x.pl>\r\nSubject: s\r\n\r\nbody\r\n";
        let m = super::parse(raw, false, false).unwrap();
        assert_eq!(m.to, "b@x.pl");
        assert_eq!(crate::model::people_in(&m.cc), [
            ("Lis Ewa".into(), "c@x.pl".into()),
            ("Dź".into(), "d@x.pl".into()),
        ]);
    }

    #[test]
    fn incoming_parenthesized_name_does_not_hide_other_recipients() {
        let raw = b"From: a@example.org\r\nTo: \"Anna (HR)\" <anna@example.org>, me@example.org\r\nSubject: s\r\n\r\nbody\r\n";
        let mail = super::parse(raw, false, false).unwrap();
        let recipients = super::recipient_mailboxes(&mail.to).unwrap();
        assert_eq!(recipients[0].name.as_deref(), Some("Anna (HR)"));
        assert_eq!(recipients[1].email.to_string(), "me@example.org");
    }

    #[test]
    fn sender_is_built_from_address_and_independent_display_name() {
        let out = super::Outgoing { id: 1, to: "other@example.org".into(), cc: String::new(), subject: "Hello".into(), body: "text".into(), html: None, inline: vec![], files: vec![] };
        for name in ["", "me@example.org", "Doe, Jane (HR)", "Jane Doe"] {
            let acc = crate::model::Account { email: "me@example.org".into(), display_name: name.into(), ..Default::default() };
            let wire = String::from_utf8(super::build_email(&acc, &out).unwrap().formatted()).unwrap();
            let parsed = super::parse(wire.as_bytes(), false, false).unwrap();
            assert_eq!(parsed.from_addr, "me@example.org");
            let expected = if name.is_empty() { "me@example.org" } else { name };
            assert_eq!(parsed.from_name, expected);
        }
    }

    #[test]
    fn page_titles_are_read() {
        let t = super::title_of("<html><head><TITLE data-x=1>\n  Cena &amp; RDA &#8211; Farmaster &#x2014; x&y  </TITLE>");
        assert_eq!(t.as_deref(), Some("Cena & RDA – Farmaster — x&y"));
        assert_eq!(super::title_of("<title>Zaloguj się – Asana</title>"), None);
        assert_eq!(super::title_of("<p>no title</p>"), None);
    }

    #[test]
    fn an_answer_to_an_invitation_carries_its_calendar_part() {
        let now = chrono::Utc::now();
        // (an English title: the calendar part goes as plain 7-bit text, readable here)
        let invite = crate::gcal::SAMPLE_INVITE.replace("Przegląd wdrożenia", "Review");
        let ics = crate::gcal::reply(&invite, "me@example.com", "accepted", now).unwrap();
        let put = |name: &str, text: &str| {
            let f = std::env::temp_dir().join(name);
            std::fs::write(&f, text).unwrap();
            f.to_string_lossy().into_owned()
        };
        let file = put("pz-test-reply.ics", &ics);
        let acc = crate::model::Account { display_name: "Me".into(), email: "me@example.com".into(), ..Default::default() };
        let out = super::Outgoing { id: 1, to: "anna@example.com".into(), cc: String::new(), subject: "Accepted: x".into(), body: "Me has accepted.".into(), html: None, inline: vec![], files: vec![file] };
        let wire = String::from_utf8(super::build_email(&acc, &out).unwrap().formatted()).unwrap();
        assert!(wire.contains("multipart/alternative") && wire.contains("Content-Type: text/calendar; method=REPLY; charset=utf-8"), "{wire}");
        assert!(wire.contains("METHOD:REPLY") && wire.contains("PARTSTAT=ACCEPTED") && !wire.contains("filename"), "{wire}");
        // any other calendar file is an ordinary attachment
        let other = put("pz-test-invite.ics", &invite);
        let wire = String::from_utf8(super::build_email(&acc, &super::Outgoing { files: vec![other], ..out }).unwrap().formatted()).unwrap();
        assert!(!wire.contains("method=REPLY") && wire.contains("filename"), "{wire}");
    }
}
