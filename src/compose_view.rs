//! The writing field of the message window: a real editor (the Edge engine, as for reading
//! formatted mail) placed in the message window, where everything shows as it will be sent —
//! formatting, pictures, the signature and the quoted message.
//!
//! - Formatting buttons above the text; Ctrl+B / I / U work as usual.
//! - A pasted (Ctrl+V) or dropped picture goes into the text, scaled to the message width;
//!   clicking a picture shows −/+/fit/remove and a corner to drag for any size.
//! - Text in Markdown (e.g. from an AI agent) is turned into formatting when pasted, and as it is
//!   typed: **bold**, *italic*, `code`, ~~struck~~, and „# ”, „- ”, „1. ”, „> ” at a line's start.
//! - The page tells the app its content after every change; pictures are files on disk
//!   (file:// addresses) until sending, when they are put inside the email.

use eframe::egui;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

pub enum Msg {
    SignatureReplaced(bool),
    Templates,
    SnapshotFailed,
    Snapshot(u64),
    InitialHtml(String),
    TemplateInserted { subject: String, ok: bool },
    /// the content now: formatted and as plain text
    Html { html: String, text: String, signature_edited: bool },
    /// a picture pasted or dropped (data: address)
    Img { data: String },
    ImageReadFailed,
    /// text in Markdown pasted, to be turned into formatting
    Md { text: String },
    /// „Popraw z AI”: the written part (pictures as [[obrazek-N]]) to correct in a style
    Ai { style: String, html: String },
    /// „Dodaj do DW” on a mailto: link: its address(es), separated by , or ;
    Cc { addr: String },
    /// „@” typed in the text and what follows it: the people to suggest are asked for
    At { q: String },
    /// a person chosen after „@”: their address(es), separated by commas, go to "Do"
    To { addr: String },
    /// the title of a pasted link's page (empty: none), for link `n`
    Title { n: u64, title: String },
    /// files dropped on the field (pictures go into the text, other files are attached)
    Dropped(Vec<String>),
    /// files being dragged over the field (true) or not any more
    Drag(bool),
    /// the person clicked into the writing field (it may have the keyboard now)
    Clicked,
    /// the writing field got the keyboard without being clicked (while it loaded, or Windows
    /// gave it back): the field chosen above gets it again
    Away,
}

/// Pictures that can go into the text itself.
pub fn is_picture(path: &str) -> bool {
    let ext = path.rsplit('.').next().unwrap_or("").to_lowercase();
    ["png", "jpg", "jpeg", "gif", "webp", "bmp"].contains(&ext.as_str()) && !path.ends_with(|c: char| c == '/' || c == '\\')
}

/// The Windows window for choosing files to attach (several at once). Empty when cancelled.
#[cfg(windows)]
pub fn pick_files(owner: Option<isize>, photo: bool) -> Vec<String> {
    use windows_sys::Win32::UI::Controls::Dialogs::{GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_PATHMUSTEXIST, OPENFILENAMEW};
    let mut buf = vec![0u16; 65536];
    let title = if photo { t!("ui.settings.account.signature_photo") } else { t!("compose.view.attach_files") };
    let title: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
    let filter: Vec<u16> = format!("{}\0*.*\0\0", t!("compose.view.all_files")).encode_utf16().collect();
    let mut ofn: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = owner.map(|h| h as *mut std::ffi::c_void).unwrap_or(std::ptr::null_mut());
    ofn.lpstrFilter = filter.as_ptr();
    ofn.lpstrFile = buf.as_mut_ptr();
    ofn.nMaxFile = buf.len() as u32;
    ofn.lpstrTitle = title.as_ptr();
    ofn.Flags = OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST;
    if !photo { ofn.Flags |= OFN_ALLOWMULTISELECT; }
    if unsafe { GetOpenFileNameW(&mut ofn) } == 0 {
        return vec![];
    }
    // one file: its full path; several: the folder, then the names, each ending with a zero
    let parts: Vec<String> = buf.split(|c| *c == 0).take_while(|p| !p.is_empty()).map(String::from_utf16_lossy).collect();
    match parts.as_slice() {
        [] => vec![],
        [one] => vec![one.clone()],
        [dir, names @ ..] => names.iter().map(|n| std::path::Path::new(dir).join(n).to_string_lossy().into_owned()).collect(),
    }
}

#[cfg(not(windows))]
pub fn pick_files(_: Option<isize>, _: bool) -> Vec<String> {
    vec![]
}

// WebView2 may release the completion handler without a result. Deliver the
// same failure as a script exception, exactly once, including submission errors.
fn completion<F: Fn(String)>(callback: F) -> impl Fn(String) {
    struct Handler<F: Fn(String)>(AtomicBool, F);
    impl<F: Fn(String)> Handler<F> {
        fn finish(&self, result: String) {
            if !self.0.swap(true, Ordering::AcqRel) { (self.1)(result); }
        }
    }
    impl<F: Fn(String)> Drop for Handler<F> {
        fn drop(&mut self) { self.finish(String::new()); }
    }
    let handler = Handler(AtomicBool::new(false), callback);
    move |result| handler.finish(result)
}

#[test]
fn body_of_dropped_editor_callback_fails_once() {
    let answers = std::cell::RefCell::new(Vec::new());
    drop(completion(|s| answers.borrow_mut().push(s)));
    let success = completion(|s| answers.borrow_mut().push(s));
    success("ok".into());
    drop(success);
    assert_eq!(answers.into_inner(), ["", "ok"]);
}

pub struct ComposeView {
    view: wry::WebView,
    _context: wry::WebContext,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    last: Option<egui::Rect>,
    visible: bool,
    /// the app asks the page for news a few times a second: how many times it asked, how
    /// many answers came back, and whether an answer is on its way
    asked: u64,
    in_flight: Arc<AtomicBool>,
    inserting: Arc<AtomicUsize>,
    last_ask: std::time::Instant,
    ctx: egui::Context,
}

/// An invisible tag in a message window's title, so its window can be found.
pub fn marker(key: u64) -> String {
    (0..10).map(|b| if (key >> b) & 1 == 1 { '\u{200C}' } else { '\u{200B}' }).collect()
}

/// The message window with this tag in its title (a window of this program).
#[cfg(windows)]
pub fn find_window(marker: &str) -> Option<isize> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowTextW, GetWindowThreadProcessId};
    struct Search {
        marker: Vec<u16>,
        found: isize,
        pid: u32,
    }
    unsafe extern "system" fn each(hwnd: HWND, l: LPARAM) -> i32 {
        let s = unsafe { &mut *(l as *mut Search) };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, &mut pid) };
        if pid != s.pid {
            return 1;
        }
        let mut buf = [0u16; 512];
        let n = unsafe { GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32) } as usize;
        let title = &buf[..n];
        if title.len() >= s.marker.len() && title.ends_with(&s.marker) {
            s.found = hwnd as isize;
            return 0;
        }
        1
    }
    let mut s = Search { marker: marker.encode_utf16().collect(), found: 0, pid: unsafe { GetCurrentProcessId() } };
    unsafe { EnumWindows(Some(each), &mut s as *mut Search as LPARAM) };
    (s.found != 0).then_some(s.found)
}

#[cfg(not(windows))]
pub fn find_window(_marker: &str) -> Option<isize> {
    None
}

pub struct Parent(pub isize);

impl raw_window_handle::HasWindowHandle for Parent {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let hwnd = std::num::NonZeroIsize::new(self.0).ok_or(raw_window_handle::HandleError::Unavailable)?;
        let raw = raw_window_handle::RawWindowHandle::Win32(raw_window_handle::Win32WindowHandle::new(hwnd));
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(raw) })
    }
}

fn bounds(r: egui::Rect) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::LogicalPosition::new(r.left() as f64, r.top() as f64).into(),
        size: wry::dpi::LogicalSize::new(r.width().max(1.0) as f64, r.height().max(1.0) as f64).into(),
    }
}

pub fn file_url(path: &str) -> String {
    let s = path.replace('\\', "/");
    let mut out = String::from("file:///");
    for c in s.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            '"' => out.push_str("%22"),
            _ => out.push(c),
        }
    }
    out
}

fn url_to_path(url: &str) -> String {
    String::from_utf8_lossy(&pct_decode(url.trim_start_matches("file:///"))).replace('/', "\\")
}

fn pct_decode(raw: &str) -> Vec<u8> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Some(v) = raw.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    out
}

impl ComposeView {
    /// Puts the editor into the message window `hwnd`, showing `page`.
    pub fn new(hwnd: isize, page: &str, ctx: egui::Context) -> Result<Self, String> {
        Self::from_file(hwnd, &crate::model::cache_put(page.as_bytes(), "html"), ctx)
    }

    pub fn from_file(hwnd: isize, file: &str, ctx: egui::Context) -> Result<Self, String> {
        match Self::new_in(hwnd, file, ctx.clone(), crate::webview::data_dir(false)) {
            Err(e) if crate::webview::busy(&e) => {
                crate::diag::log("writing field: browser folder in use by another copy of the app, using a second one");
                Self::new_in(hwnd, file, ctx, crate::webview::data_dir(true))
            }
            other => other,
        }
    }

    fn new_in(hwnd: isize, file: &str, ctx: egui::Context, dir: Option<std::path::PathBuf>) -> Result<Self, String> {
        let mut context = wry::WebContext::new(dir);
        let (tx, rx) = channel();
        let start_url = file_url(file);
        let (drop_tx, drop_ctx) = (tx.clone(), ctx.clone());
        let (nav_tx, nav_ctx) = (tx.clone(), ctx.clone());
        let start = std::path::PathBuf::from(file);
        let started = AtomicBool::new(false);
        let view = wry::WebViewBuilder::new_with_web_context(&mut context)
            .with_url(start_url)
            // made shown but outside the window, and never hidden (WebView2 takes the keyboard
            // when a hidden view is shown again): moved in and out instead
            .with_visible(true)
            // the writing field takes the keyboard only when clicked (or asked to): never by itself
            // when it is made or has loaded, so typing in "Do" goes on undisturbed
            .with_focused(false)
            .with_bounds(bounds(crate::webview::away()))
            .with_background_color(if crate::theme::is_dark() { (0x1E, 0x1F, 0x22, 255) } else { (255, 255, 255, 255) })
            // the page never goes anywhere else; links open in the web browser
            .with_navigation_handler(move |url| {
                if crate::webview::is_page(&url, &start) {
                    return !started.swap(true, Ordering::Relaxed);
                }
                if url.starts_with("about:") {
                    return true;
                }
                // a click inside the page (see its script): only a note, the page stays
                if url.starts_with("pzfocus:") {
                    let _ = nav_tx.send(if url.contains("away") { Msg::Away } else { Msg::Clicked });
                    nav_ctx.request_repaint();
                    return false;
                }
                // typed after „@” (at once, not with the next question: the list follows each key)
                if let Some(q) = url.strip_prefix("pzat://q/x") {
                    let _ = nav_tx.send(Msg::At { q: String::from_utf8_lossy(&pct_decode(q)).into_owned() });
                    nav_ctx.request_repaint();
                    return false;
                }
                // (not in a test run: a quoted mail can navigate by itself)
                if !crate::unseen() && std::env::var_os("POCZTA_OFFLINE").is_none()
                    && (url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:"))
                {
                    let _ = std::process::Command::new("rundll32").args(["url.dll,FileProtocolHandler", &url]).spawn();
                }
                false
            })
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            // files dragged in from outside come here (with their paths): pictures into the text,
            // anything else attached to the message
            .with_drag_drop_handler(move |e| {
                let msg = match e {
                    wry::DragDropEvent::Enter { .. } => Msg::Drag(true),
                    wry::DragDropEvent::Leave => Msg::Drag(false),
                    wry::DragDropEvent::Drop { paths, .. } => {
                        let _ = drop_tx.send(Msg::Drag(false));
                        Msg::Dropped(paths.iter().filter(|p| p.is_file()).map(|p| p.to_string_lossy().into_owned()).collect())
                    }
                    wry::DragDropEvent::Over { .. } => return true,
                    _ => return true,
                };
                let _ = drop_tx.send(msg);
                drop_ctx.request_repaint();
                true
            })
            .build_as_child(&Parent(hwnd))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            view,
            _context: context,
            tx,
            rx,
            last: None,
            visible: false,
            asked: 0,
            in_flight: Arc::new(AtomicBool::new(false)),
            inserting: Arc::default(),
            last_ask: std::time::Instant::now(),
            ctx,
        })
    }

    /// Asks the page what happened since last time (typing, pasted pictures, Markdown), a few
    /// times a second. `now`: right away (e.g. before sending).
    pub fn poll(&mut self, now: bool) {
        if self.inserting.load(Ordering::Acquire) != 0 || self.in_flight.load(Ordering::Relaxed) || (!now && self.last_ask.elapsed() < std::time::Duration::from_millis(150)) {
            return;
        }
        self.asked += 1;
        let seq = self.asked;
        self.last_ask = std::time::Instant::now();
        self.in_flight.store(true, Ordering::Relaxed);
        let (tx, flight, ctx) = (self.tx.clone(), self.in_flight.clone(), self.ctx.clone());
        let script = if now { "window.pzTake ? window.pzTake(true) : '[]'" } else { "window.pzTake ? window.pzTake() : '[]'" };
        let _ = self.view.evaluate_script_with_callback(script, completion(move |answer: String| {
            // the answer is the page's text, written as JSON
            let list = serde_json::from_str::<String>(&answer)
                .ok()
                .and_then(|s| serde_json::from_str::<Vec<serde_json::Value>>(&s).ok())
                .unwrap_or_default();
            let ready = list.iter().any(|v| v["t"].as_str() == Some("html"));
            let reading = list.iter().any(|v| v["t"].as_str() == Some("reading"));
            for v in list {
                let s = |k: &str| v[k].as_str().unwrap_or("").to_string();
                let msg = match v["t"].as_str() {
                    Some("html") => Msg::Html { html: s("html"), text: s("text"), signature_edited: v["signatureEdited"].as_bool().unwrap_or(false) },
                    Some("initial") => Msg::InitialHtml(s("html")),
                    Some("img") => Msg::Img { data: s("data") },
                    Some("img-error") => Msg::ImageReadFailed,
                    Some("md") => Msg::Md { text: s("text") },
                    Some("templates") => Msg::Templates,
                    Some("ai") => Msg::Ai { style: s("style"), html: s("html") },
                    Some("cc") => Msg::Cc { addr: s("addr") },
                    Some("to") => Msg::To { addr: s("addr") },
                    // a pasted link: its page's title is fetched meanwhile
                    Some("link") => {
                        let (url, n, tx, ctx) = (s("url"), v["n"].as_u64().unwrap_or(0), tx.clone(), ctx.clone());
                        if std::env::var_os("POCZTA_OFFLINE").is_some() {
                            let _ = tx.send(Msg::Title { n, title: String::new() });
                            ctx.request_repaint();
                            continue;
                        }
                        std::thread::spawn(move || {
                            let _ = tx.send(Msg::Title { n, title: crate::net::page_title(&url).unwrap_or_default() });
                            ctx.request_repaint();
                        });
                        continue;
                    }
                    _ => continue,
                };
                let _ = tx.send(msg);
            }
            if now && !reading {
                let _ = tx.send(if ready { Msg::Snapshot(seq) } else { Msg::SnapshotFailed });
            }
            flight.store(false, Ordering::Relaxed);
            ctx.request_repaint();
        }));
    }

    /// The number the next question will have (to wait for its answer).
    pub fn resume_editing(&self) {
        let _ = self.view.evaluate_script("document.getElementById('pz-ed')?.removeAttribute('inert')");
    }

    pub fn next_question(&self) -> u64 {
        self.asked + 1
    }

    /// Shows the editor over `rect` of the message window (None: hidden, e.g. while a list of
    /// addresses is open above it).
    pub fn place(&mut self, rect: Option<egui::Rect>) {
        match rect {
            Some(r) => {
                if self.last != Some(r) {
                    let _ = self.view.set_bounds(bounds(r));
                    self.last = Some(r);
                }
                self.visible = true;
            }
            None => {
                // moved out of sight (not hidden)
                if self.visible {
                    let _ = self.view.set_bounds(bounds(crate::webview::away()));
                    self.last = None;
                    self.visible = false;
                }
            }
        }
    }

    /// The keyboard into the writing field, on purpose (not handed back to the fields above).
    pub fn focus(&self) {
        let _ = self.view.evaluate_script("window.pzWant&&window.pzWant()");
        let _ = self.view.focus();
        // and the text cursor into the text itself (not just the page)
        let _ = self.view.evaluate_script("window.pzWant&&window.pzWant();var e=document.getElementById('pz-ed');if(e&&document.activeElement!==e){e.focus();}");
    }

    pub fn messages(&self) -> Vec<Msg> {
        self.rx.try_iter().collect()
    }

    /// The corrected text back in the field (or why it couldn't be corrected).
    pub fn ai_done(&self, result: &Result<String, String>) {
        let js = match result {
            Ok(h) => format!("window.pzAiDone({})", serde_json::to_string(h).unwrap_or_default()),
            Err(e) => format!("window.pzAiFail({})", serde_json::to_string(e).unwrap_or_default()),
        };
        let _ = self.view.evaluate_script(&js);
    }

    /// Runs a piece of the page's script (tests).
    pub fn run_js(&self, js: &str) {
        let _ = self.view.evaluate_script(js);
    }

    /// A pasted link gets its page's title (or keeps the short address when `title` is empty).
    pub fn link_title(&self, n: u64, title: &str) {
        let _ = self.view.evaluate_script(&format!("window.pzTitle({n},{})", serde_json::to_string(title).unwrap_or_default()));
    }

    /// The people to suggest after „@” for what was typed `q` (an older answer is ignored), each
    /// with the address(es) choosing it adds.
    pub fn at_list(&self, q: &str, found: &[(&crate::contacts::Contact, String)]) {
        let list: Vec<serde_json::Value> = found
            .iter()
            .map(|(c, h)| {
                let (n, s) = c.label();
                serde_json::json!({ "n": n, "s": s, "h": h, "g": !c.members.is_empty() })
            })
            .collect();
        let js = format!("window.pzAt&&window.pzAt({},{})", serde_json::to_string(q).unwrap_or_default(), serde_json::Value::Array(list));
        let _ = self.view.evaluate_script(&js);
    }

    /// A picture of the writing field (PNG) into `out` (shown under a question asked over it).
    pub fn capture(&self, out: Arc<std::sync::Mutex<Option<Vec<u8>>>>) {
        let ctx = self.ctx.clone();
        crate::webview::capture_png(&self.view, move |png| {
            if let Ok(mut g) = out.lock() {
                *g = Some(png);
            }
            ctx.request_repaint();
        });
    }

    pub fn replace_signature(&self, html: Option<String>) -> bool {
        let js = format!("window.pzSignature({})", serde_json::json!(html));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.view.evaluate_script_with_callback(&js, completion(move |answer| {
            let _ = tx.send(Msg::SignatureReplaced(answer == "true"));
            ctx.request_repaint();
        })).is_ok()
    }

    /// Ask for one snapshot on Save, even if the last keystroke hasn't been polled.
    pub fn read_signature(&self, done: impl Fn(String) + Send + 'static) -> bool {
        self.view.evaluate_script_with_callback("window.pzReadSignature?.()", completion(done)).is_ok()
    }

    fn insert_content(&self, script: &str) {
        let (counter, tx, ctx) = (self.inserting.clone(), self.tx.clone(), self.ctx.clone());
        counter.fetch_add(1, Ordering::Relaxed);
        let _ = self.view.evaluate_script_with_callback(script, completion(move |answer| {
            if answer != "true" { let _ = tx.send(Msg::ImageReadFailed); }
            counter.fetch_sub(1, Ordering::Release);
            ctx.request_repaint();
        }));
    }

    /// Puts formatted text in at the cursor.
    pub fn insert_html(&self, html: &str) {
        let js = format!("window.pzInsertHtml({})", serde_json::to_string(html).unwrap_or_default());
        self.insert_content(&js);
    }

    pub fn insert_template(&self, html: &str, subject: String) -> bool {
        let js = format!("window.pzInsertTemplate({})", serde_json::json!(html));
        let (tx, ctx) = (self.tx.clone(), self.ctx.clone());
        self.view.evaluate_script_with_callback(&js, completion(move |answer| {
            let _ = tx.send(Msg::TemplateInserted { subject: subject.clone(), ok: answer == "true" });
            ctx.request_repaint();
        })).is_ok()
    }

    /// Puts a picture (a file on disk) in at the cursor, `width` wide.
    pub fn insert_image(&self, path: &str, width: u32) {
        let js = format!("window.pzInsertImg({}, {width})", serde_json::to_string(&file_url(path)).unwrap_or_default());
        self.insert_content(&js);
    }
}

/// A picture sent by the page (data: address) saved as a file: (file, width to show it at).
pub fn save_data_image(data: &str) -> Option<(String, u32)> {
    use base64::Engine;
    let (head, b64) = data.split_once(',')?;
    let ext = head.split('/').nth(1).and_then(|x| x.split(';').next()).unwrap_or("png");
    let ext = if ext == "jpeg" { "jpg" } else { ext };
    let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim()).ok()?;
    let (_, file, w) = crate::rich::store_picture(&bytes, ext)?;
    Some((file, w))
}

/// The written message ready to send: pictures from disk (and any data: pictures) put inside
/// the email under content ids. Returns the HTML and (content id, file) for each picture.
pub fn to_email(html: &str) -> (String, Vec<(String, String)>) {
    convert_email(html, false).unwrap_or_default()
}

type EmailHtml = (String, Vec<(String, String)>);

pub fn convert_email(html: &str, require_images: bool) -> std::io::Result<EmailHtml> {
    use base64::Engine;
    let mut out = String::with_capacity(html.len());
    let mut inline: Vec<(String, String)> = Vec::new();
    let mut seen: std::collections::HashMap<String, String> = Default::default();
    let mut rest = html;
    // where the last '<' and '>' of `out` are (kept as it grows: searching back each time made a
    // long message quadratic)
    let (mut lt, mut gt) = (None, None);
    fn push(out: &mut String, s: &str, lt: &mut Option<usize>, gt: &mut Option<usize>) {
        if let Some(p) = s.rfind('<') {
            *lt = Some(out.len() + p);
        }
        if let Some(p) = s.rfind('>') {
            *gt = Some(out.len() + p);
        }
        out.push_str(s);
    }
    while let Some(i) = rest.find("src=\"") {
        push(&mut out, &rest[..i + 5], &mut lt, &mut gt);
        let after = &rest[i + 5..];
        let Some(end) = after.find('"') else {
            rest = after;
            break;
        };
        let url = &after[..end];
        // only a picture tag's own src (escaped text such as `&lt;img src="…"` is not a picture),
        // and from disk only the app's own cache: a quoted or agent-written message must not be
        // able to name any other file to be sent along
        let in_img = rest.as_bytes()[..i].last().is_some_and(u8::is_ascii_whitespace) && match (lt, gt) {
            (Some(lt), gt) if gt.is_none_or(|g| g < lt) => out[lt..].get(..4).is_some_and(|t| t.eq_ignore_ascii_case("<img")),
            _ => false,
        };
        if !in_img {
            rest = after;
            continue;
        }
        let replaced = if url.starts_with("file:///") || url.starts_with("data:image/") {
            if let Some(cid) = seen.get(url) {
                Some(cid.clone())
            } else {
                let file = if url.starts_with("file:///") {
                    Some(url_to_path(url)).filter(|p| in_cache(p))
                } else {
                    url.split_once(',').and_then(|(h, b)| {
                        // (the type names the file: only picture types, never a path)
                        let ext = match h.split('/').nth(1).and_then(|x| x.split(';').next()).unwrap_or("png").to_ascii_lowercase().as_str() {
                            "png" => "png",
                            "jpeg" | "jpg" => "jpg",
                            "gif" => "gif",
                            "webp" => "webp",
                            "avif" => "avif",
                            "bmp" => "bmp",
                            "tiff" => "tiff",
                            _ => return None,
                        };
                        let compact: String = b.split_ascii_whitespace().collect();
                        let bytes = base64::engine::general_purpose::STANDARD.decode(compact).ok()?;
                        crate::model::cache_put_checked(&bytes, ext).ok()
                    })
                };
                file.map(|f| {
                    let cid = format!("img{}-{}@poczta", inline.len() + 1, crate::share::new_token().get(..10).unwrap_or("x"));
                    inline.push((cid.clone(), f));
                    seen.insert(url.to_string(), cid.clone());
                    cid
                })
            }
        } else {
            None
        };
        match replaced {
            Some(cid) => push(&mut out, &format!("cid:{cid}"), &mut lt, &mut gt),
            None if require_images && url.starts_with("file:") => {
                return Err(std::io::Error::other("Missing embedded image"));
            }
            None if url.starts_with("file:") => {}
            None => push(&mut out, url, &mut lt, &mut gt),
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    let out = out.replace(" pz-sel", "").replace("class=\"pz-sel\"", "");
    Ok((format!("<div class=\"pz-message\" style=\"font-family:'Segoe UI',Arial,sans-serif;font-size:14px;color:#222\">{out}</div>"), inline))
}

/// A file in the app's cache, where every picture of the editor, a signature and received mail
/// is kept.
fn in_cache(path: &str) -> bool {
    match (std::fs::canonicalize(path), std::fs::canonicalize(crate::model::cache_dir())) {
        (Ok(f), Ok(dir)) => f.starts_with(dir) && f.is_file(),
        _ => false,
    }
}

/// Older mail caches may contain images from nested .eml attachments.
/// A conflicting ID is not a safe basis for forwarding either file.
pub(crate) fn inline_file<'a>(inline: &'a [(String, String)], id: &str) -> Option<&'a str> {
    let mut files = inline.iter().filter(|(cid, _)| cid.eq_ignore_ascii_case(id)).map(|(_, file)| file.as_str());
    let first = files.next()?;
    files.all(|file| file == first).then_some(first)
}

/// Pictures of another message shown from their files (cid: → file://), for quoting it.
pub fn show_cids(html: &str, inline: &[(String, String)]) -> String {
    if inline.is_empty() { return html.to_owned() }
    // Only actual image sources may become file URLs, never quoted prose or links.
    let mut doc = scraper::Html::parse_fragment(html);
    let mut changed = false;
    for node in doc.tree.values_mut() {
        let scraper::Node::Element(el) = node else { continue };
        if el.name() != "img" { continue }
        for (name, value) in &mut el.attrs {
            if &*name.local != "src" || !value.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("cid:")) { continue }
            if let Some(file) = inline_file(inline, &value[4..]) {
                *value = file_url(file).into();
                changed = true;
            }
        }
    }
    if changed { doc.root_element().inner_html() } else { html.to_owned() }
}

/// Only the inside of an email's page (no scripts, no page head).
pub fn body_of(html: &str) -> String {
    // ASCII only: full lowercasing changes byte lengths (İ, the Kelvin sign) and the cuts below would miss
    // a char boundary
    let lower = html.to_ascii_lowercase();
    let (mut inner, head) = match (lower.find("<body"), lower.rfind("</body>")) {
        (Some(a), Some(b)) if a < b => {
            let start = lower[a..].find('>').map(|x| a + x + 1).unwrap_or(a);
            (html[start..b].to_string(), &html[..a])
        }
        _ => (html.to_string(), ""),
    };
    // Styles already inside a saved fragment stay there. Import only the styles before <body>.
    let styles: String = {
        let lower = &lower[..head.len()];
        let mut s = String::new();
        let mut from = 0;
        while let Some(i) = lower[from..].find("<style") {
            let a = from + i;
            let Some(e) = lower[a..].find("</style>") else { break };
            s.push_str(&head[a..a + e + 8]);
            from = a + e + 8;
        }
        s
    };
    loop {
        let l = inner.to_ascii_lowercase();
        let Some(a) = l.find("<script") else { break };
        let b = l[a..].find("</script>").map(|x| a + x + 9).unwrap_or(inner.len());
        inner.replace_range(a..b, "");
    }
    format!("{styles}{inner}")
}

#[test]
fn body_of_preserves_styles_without_duplicating_a_saved_quote() {
    let svg = r#"<img src="data:image/svg+xml,%3Csvg%2F%3E">"#;
    assert!(convert_email(svg, true).unwrap().0.contains(svg));
    assert!(convert_email(r#"<p>Type src="</p><img src="file:///C:/missing.png">"#, true).is_err());
    assert_eq!(convert_email("<img src=\"data:image/png;base64,YQ\n==\">", true).unwrap().1.len(), 1);
    let (_, inline) = convert_email(r#"<img data-src="data:image/svg+xml,unused" src="data:image/png;base64,YQ==">"#, true).unwrap();
    assert_eq!(inline.len(), 1);
    let (_, inline) = convert_email(r#"<img src="data:image/avif;base64,AAAAIGZ0eXBhdmlm">"#, true).unwrap();
    assert!(inline[0].1.ends_with(".avif"));
    assert!(convert_email(r#"<img src="file:///C:/missing-private-path.png">"#, true).is_err());
    let style = "<style>p{color:inherit}</style>";
    let sent = format!(r#"<html><head><style>body{{margin:0}}</style></head><body><div class="pz-message"><p>Own text</p><div class="pz-quote">{style}<p>Quoted text</p></div></div></body></html>"#);
    let fragment = body_of(&sent);
    assert!(fragment.starts_with("<style>body{margin:0}</style>"));
    assert_eq!(fragment.matches(style).count(), 1);
    assert_eq!(body_of(&fragment), fragment);
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The editor page: `content` is what the field starts with (text, signature, quoted message).
/// Only the page's own script runs (CSP with a nonce): a quoted or draft email keeps its
/// `onerror=`, `javascript:` links and the like, and they must not touch the draft.
pub fn page(content: &str) -> String {
    editor_page(content, None)
}

pub fn signature_page(content: &str, editable: bool) -> String {
    editor_page(content, Some(editable))
}

fn editor_page(content: &str, signature: Option<bool>) -> String {
    // one nonce per run: the same page then stays one file in the cache (`body_of` removes every
    // `<script` of the email, so knowing the nonce gives an email nothing to run)
    static NONCE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let nonce = NONCE.get_or_init(crate::share::new_token);
    format!(
        r##"<!doctype html><html lang="pl"><head><meta charset="utf-8"><meta http-equiv="Content-Security-Policy" content="script-src 'nonce-{nonce}'; object-src 'none'; frame-src 'none'{images}"><meta name="color-scheme" content="light">
<style>
html,body{{margin:0;background:#fff;font-family:'Segoe UI',Arial,sans-serif;font-size:14px;color:#222;color-scheme:light}}
#pz-bar{{position:sticky;top:0;z-index:30;display:flex;flex-wrap:wrap;align-items:center;gap:1px;padding:4px 6px;background:#fff;border-bottom:1px solid #e6e8eb;user-select:none;font-family:'Segoe UI',Arial,sans-serif}}
#pz-bar button{{border:0;background:transparent;min-width:30px;height:28px;padding:0 6px;border-radius:5px;font-family:inherit;font-size:15px;color:#333;cursor:pointer}}
#pz-bar button:hover{{background:#eef1f5}}
#pz-bar .sep{{width:1px;height:18px;background:#e3e5e8;margin:0 6px}}
#pz-bar .hint{{margin-left:auto;color:#9aa0a6;font-size:11.5px;padding-right:4px}}
@media (max-width:820px){{#pz-bar .hint{{display:none}}}}
#pz-colors{{position:fixed;display:none;z-index:40;background:#fff;border:1px solid #d9dce0;border-radius:8px;box-shadow:0 4px 14px rgba(0,0,0,.14);padding:6px;gap:4px}}
#pz-colors span{{display:inline-block;width:20px;height:20px;border-radius:4px;cursor:pointer;border:1px solid rgba(0,0,0,.1)}}
#pz-ed{{padding:12px 16px 60px;outline:none;min-height:calc(100vh - 37px);box-sizing:border-box;word-wrap:break-word;line-height:1.45}}
#pz-ed img{{max-width:100%;height:auto}}
#pz-ed img.pz-sel{{outline:2px solid #1e6fd9;outline-offset:1px}}
#pz-ed h1,#pz-ed h2,#pz-ed h3{{margin:.5em 0 .3em;line-height:1.25}}
#pz-ed ul,#pz-ed ol{{margin:.3em 0;padding-left:1.6em}}
#pz-ed pre{{background:#f4f5f7;padding:8px 10px;border-radius:6px;white-space:pre-wrap}}
#pz-ed code{{background:#f0f1f3;padding:1px 4px;border-radius:4px;font-family:Consolas,monospace}}
#pz-ed table.md{{border-collapse:collapse}} #pz-ed table.md td,#pz-ed table.md th{{border:1px solid #d6d9dd;padding:4px 8px}}
#pz-ed blockquote{{margin:.4em 0;padding-left:10px;border-left:3px solid #d6d9dd;color:#555}}
.pz-quote{{margin-top:18px;padding-top:8px;border-top:1px solid #e6e8eb}}
.pz-quote-head{{color:#666;font-size:12.5px;margin-bottom:8px}}
#pz-img,#pz-a{{position:absolute;display:none;z-index:25;align-items:center;gap:2px;background:#fff;border:1px solid #d9dce0;border-radius:7px;box-shadow:0 2px 10px rgba(0,0,0,.14);padding:3px;font-family:'Segoe UI',Arial,sans-serif;user-select:none}}
#pz-img button,#pz-a button{{border:0;background:transparent;height:26px;min-width:26px;padding:0 7px;border-radius:5px;font-size:13px;cursor:pointer;color:#333}}
#pz-img button:hover,#pz-a button:hover{{background:#eef1f5}}
#pz-a{{max-width:calc(100vw - 16px)}}#pz-a button{{flex:none;white-space:nowrap}}
#pz-ah{{max-width:280px;min-width:0;flex:0 1 auto;overflow:hidden;text-overflow:ellipsis;white-space:nowrap;font-size:12px;color:#1e6fd9;padding:0 6px}}
#pz-w{{font-size:12px;color:#777;padding:0 6px;min-width:52px;text-align:center}}
#pz-ai{{color:#6a3fd1!important;font-size:13px!important;font-weight:600}}
#pz-ai.busy{{color:#888!important;cursor:wait}}
#pz-undo{{display:none;font-size:13px!important;color:#1e6fd9!important}}
#pz-aimenu{{position:fixed;display:none;flex-direction:column;z-index:40;width:270px;background:#fff;border:1px solid #d9dce0;border-radius:8px;box-shadow:0 4px 14px rgba(0,0,0,.14);padding:4px;font-family:'Segoe UI',Arial,sans-serif;user-select:none}}
#pz-aimenu .head{{font-size:11.5px;color:#888;padding:4px 8px 6px}}
#pz-aimenu .it{{display:flex;gap:8px;padding:6px 8px;border-radius:6px;cursor:pointer}}
#pz-aimenu .it:hover{{background:#eef1f5}}
#pz-aimenu .ck{{width:14px;color:#1e6fd9;font-size:13px}}
#pz-aimenu .l{{font-size:12.5px;font-weight:600;color:#222}}
#pz-aimenu .h{{font-size:11.5px;color:#777}}
#pz-drop{{position:fixed;display:none;inset:6px;z-index:60;border:2px dashed #1e6fd9;border-radius:10px;background:rgba(240,246,255,.94);color:#1e6fd9;font:600 15px 'Segoe UI',Arial,sans-serif;align-items:center;justify-content:center;text-align:center;pointer-events:none}}
#pz-drop small{{display:block;font-weight:400;font-size:12.5px;color:#4a6fa5;margin-top:4px}}
#pz-toast{{position:fixed;display:none;left:12px;right:12px;bottom:12px;z-index:50;background:#fdecea;color:#8a1c12;border:1px solid #f3c2bc;border-radius:7px;padding:8px 12px;font-size:12.5px;font-family:'Segoe UI',Arial,sans-serif}}
#pz-ed[contenteditable=false]{{opacity:.55;cursor:wait}}
#pz-handle{{position:absolute;display:none;z-index:26;width:12px;height:12px;background:#1e6fd9;border:2px solid #fff;border-radius:3px;cursor:nwse-resize;box-shadow:0 0 0 1px #1e6fd9}}
#pz-at{{position:fixed;display:none;z-index:45;min-width:240px;max-width:min(420px,calc(100vw - 16px));background:#fff;border:1px solid #d9dce0;border-radius:8px;box-shadow:0 4px 14px rgba(0,0,0,.14);padding:4px;font-family:'Segoe UI',Arial,sans-serif;user-select:none;box-sizing:border-box;overflow-y:auto}}
{dark}
{signature_css}
::-webkit-scrollbar{{width:10px;height:10px}}::-webkit-scrollbar-thumb{{background:#cfd3d8;border-radius:5px;border:2px solid #fff}}::-webkit-scrollbar-thumb:hover{{background:#aeb4bb}}::-webkit-scrollbar-button{{display:none}}
</style></head><body>
<div id="pz-bar">
<button data-c="bold" title="{t_bold}"><b>B</b></button>
<button data-c="italic" title="{t_italic}"><i>I</i></button>
<button data-c="underline" title="{t_underline}"><u>U</u></button>
<button data-c="strikeThrough" title="{t_strike}"><s>S</s></button>
<span class="sep"></span>
<button data-size="-1" title="{t_smaller}" style="font-size:12px">A−</button>
<button data-size="1" title="{t_larger}" style="font-size:17px">A+</button>
<button id="pz-col" title="{t_colour}" style="color:#c62828;font-weight:700;text-decoration:underline">A</button>
<span class="sep"></span>
<button data-block="h2" title="{t_heading}" style="font-weight:700">H</button>
<button data-c="insertUnorderedList" title="{t_list}">• ≡</button>
<button data-c="insertOrderedList" title="{t_numbered}">1.</button>
<button id="pz-link" title="{t_link}">🔗</button>
<button data-c="removeFormat" title="{t_clear}" style="font-size:13px">T̸</button>
<span class="sep"></span>
<button id="pz-ai" title="{t_ai_tip}">{t_ai}</button>
<button id="pz-undo" title="{t_undo_tip}">{t_undo}</button>
<span class="hint">{t_hint}</span>
</div>
<div id="pz-colors"></div>
<div id="pz-aimenu"><div class="head">{t_ai_style}</div>{aimenu}</div>
<div id="pz-toast"></div>
<div id="pz-drop"><div>{t_drop}<small>{t_drop_note}</small></div></div>
<div id="pz-ed" contenteditable="true" spellcheck="true" lang="pl">{content}</div>
<div id="pz-img"><button data-w="-" title="{t_pic_smaller}">−</button><span id="pz-w"></span><button data-w="+" title="{t_pic_larger}">+</button><button data-w="fit" title="{t_pic_fit_tip}">{t_pic_fit}</button><button data-w="orig" title="{t_pic_orig}">100%</button><button data-w="del" title="{t_pic_remove}">🗑</button></div>
<div id="pz-a"><span id="pz-ah"></span><button data-a="cc">{t_link_cc}</button><button data-a="edit">{t_link_edit}</button><button data-a="off">{t_link_remove}</button></div>
<div id="pz-handle" title="{t_drag}"></div>
<script nonce="{nonce}">
var pzPtr=0;
document.addEventListener('pointerdown',function(){{pzPtr=Date.now();try{{location.href='pzfocus://in'}}catch(e){{}}}},true);
window.pzWant=function(){{pzPtr=Date.now();}};
window.addEventListener('focus',function(){{var at=Date.now();setTimeout(function(){{if(Math.abs(pzPtr-at)>800&&document.hasFocus()){{try{{location.href='pzfocus://away'}}catch(e){{}}}}}},250);}});
(function(){{
const ed=document.getElementById('pz-ed'),bar=document.getElementById('pz-bar'),box=document.getElementById('pz-img'),handle=document.getElementById('pz-handle'),cols=document.getElementById('pz-colors');
const MAXW={maxw},signatureMode={signature_mode};
try{{document.execCommand('styleWithCSS',false,true);document.execCommand('defaultParagraphSeparator',false,'div');}}catch(e){{}}
let Q=[],reading=0;
// Our sent HTML wraps the whole field. Restore its signature and quote as separate children.
const isStyle=n=>n.nodeType===1&&n.tagName==='STYLE';
for(;;){{
 const nodes=Array.from(ed.childNodes).filter(n=>!isStyle(n)&&n.nodeType!==8&&(n.nodeType!==3||n.textContent.trim()));
 const wrapper=nodes[0];
 if(nodes.length!==1||wrapper.nodeType!==1||!wrapper.classList.contains('pz-message'))break;
 wrapper.replaceWith(...wrapper.childNodes);
}}
function post(o){{if(o.t==='html')Q=Q.filter(x=>x.t!=='html');Q.push(o);}}
window.pzDrag=function(on){{document.getElementById('pz-drop').style.display=on?'flex':'none';}};
window.pzTake=function(fresh){{if(fresh){{ed.inert=true;sync();}}const q=Q;Q=[];if(reading)q.push({{t:'reading'}});return JSON.stringify(q);}};
// (the invisible space that keeps typing out of a formatted word, see mdType, is not sent: taken out
// of the written part (the start of the html), not of the signature or the quoted mail)
const ZW=String.fromCharCode(8203),noZw=x=>x.split(ZW).join('');
const currentSig=()=>ed.querySelector(':scope > .pz-sig');
function signatureContent(){{
 const sig=currentSig();
 if(!sig?.querySelector('.pz-sel,[class=""]'))return sig?.innerHTML;
 const copy=sig.cloneNode(true);
 copy.querySelectorAll('.pz-sel,[class=""]').forEach(x=>{{x.classList.remove('pz-sel');if(!x.className)x.removeAttribute('class');}});
 return copy.innerHTML;
}}
ed.querySelectorAll('.pz-sig,.pz-quote,blockquote').forEach(x=>x.setAttribute('spellcheck','false'));
if(!signatureMode)Q.push({{t:'initial',html:ed.innerHTML}});
let automaticSig=signatureContent();
function sync(){{if(signatureMode)return;let h=ed.innerHTML;if(ownNodes().some(x=>x.textContent.includes(ZW))){{const d=ownHtml(),o=d.innerHTML;
 if(h.startsWith(o)){{const w=document.createTreeWalker(d,NodeFilter.SHOW_TEXT);for(let x;(x=w.nextNode());)x.data=noZw(x.data);h=d.innerHTML+h.slice(o.length);}}}}
 post({{t:'html',html:h,text:noZw(ed.innerText),signatureEdited:signatureContent()!==automaticSig}});}}
window.pzSignature=html=>{{
 const old=currentSig();
 if(signatureContent()!==automaticSig){{sync();return false;}}
 if(old?.contains(sel))select(null);
 if(!html)old?.remove();
 else {{
  const sig=old||document.createElement('div');
  sig.className='pz-sig';sig.spellcheck=false;sig.innerHTML=html;
  if(!old)ed.insertBefore(sig,ed.querySelector(':scope > .pz-quote'));
 }}
 automaticSig=signatureContent();
 sync();return true;
}};
let saved=null;
function saveSel(){{const s=getSelection();if(s.rangeCount&&ed.contains(s.anchorNode))saved=s.getRangeAt(0).cloneRange();}}
function restore(){{ed.focus();if(saved){{const s=getSelection();s.removeAllRanges();s.addRange(saved);}}}}
document.addEventListener('selectionchange',saveSel);
ed.addEventListener('input',()=>{{sync();place();}});
function fitWidth(){{return Math.max(80,ed.clientWidth-40);}}
window.pzInsertHtml=function(h){{const paused=ed.inert;ed.inert=false;try{{restore();const ok=ed.isContentEditable&&document.execCommand('insertHTML',false,h);sync();return ok;}}finally{{ed.inert=paused;}}}};
window.pzInsertTemplate=function(h){{
 restore();
 const s=getSelection(), blocked=Array.from(ed.querySelectorAll('.pz-sig,.pz-quote,.pz-quote-head,.pz-unverified,blockquote'));
 const range=s.rangeCount?s.getRangeAt(0):null;
 const tail=Array.from(ed.childNodes).find(isTail);
 const own=document.createRange();
 own.selectNodeContents(ed);
 if(tail)own.setEndBefore(tail);
 if(!range||!ed.contains(range.commonAncestorContainer)||blocked.some(n=>range.intersectsNode(n))
    ||range.compareBoundaryPoints(Range.END_TO_END,own)>0){{
  const fresh=document.createRange(), first=Array.from(ed.childNodes).find(n=>blocked.includes(n));
  const line=document.createElement('div');line.append(document.createElement('br'));
  ed.insertBefore(line,first||ed.firstChild);fresh.selectNodeContents(line);fresh.collapse(true);
  s.removeAllRanges();s.addRange(fresh);
 }}
 const ok=ed.isContentEditable&&document.execCommand('insertHTML',false,h);sync();return ok;
}};
ed.addEventListener('keydown',e=>{{if(!signatureMode&&e.ctrlKey&&e.shiftKey&&!e.altKey&&e.code==='KeyT'&&!e.isComposing){{e.preventDefault();post({{t:'templates'}});}}}});
window.pzInsertImg=function(src,w){{w=Math.min(w,MAXW,fitWidth());return window.pzInsertHtml('<img src="'+src+'" width="'+w+'" style="width:'+w+'px;max-width:100%;height:auto"><br>');}};
bar.addEventListener('mousedown',e=>{{if(e.target.closest('button'))e.preventDefault();}});
bar.addEventListener('click',e=>{{
 const b=e.target.closest('button');if(!b||b.id==='pz-ai'||b.id==='pz-undo')return;restore();
 if(b.dataset.c){{document.execCommand(b.dataset.c,false,null);}}
 else if(b.dataset.size){{let cur=parseInt(document.queryCommandValue('fontSize'))||3;document.execCommand('fontSize',false,Math.max(1,Math.min(7,cur+parseInt(b.dataset.size))));}}
 else if(b.dataset.block){{const cur=(document.queryCommandValue('formatBlock')||'').toLowerCase();document.execCommand('formatBlock',false,cur===b.dataset.block?'div':b.dataset.block);}}
 else if(b.id==='pz-link'){{const a=linkAt(),u=prompt('{t_link_prompt}',a?a.getAttribute('href')||'':'https://');if(u!==null&&a)setLink(a,u.trim());else if(u&&u.trim())document.execCommand('createLink',false,u.trim());}}
 else if(b.id==='pz-col'){{const r=b.getBoundingClientRect();cols.style.left=r.left+'px';cols.style.top=(r.bottom+4)+'px';cols.style.display=cols.style.display==='flex'?'none':'flex';return;}}
 sync();
}});
['#222222','#c62828','#1e6fd9','#2e7d32','#e65100','#6a1b9a','#757575','#00897b','#ad1457'].forEach(c=>{{const s=document.createElement('span');s.style.background=c;s.title=c;s.addEventListener('mousedown',e=>{{e.preventDefault();restore();document.execCommand('foreColor',false,c);cols.style.display='none';sync();}});cols.appendChild(s);}});
document.addEventListener('mousedown',e=>{{if(!e.target.closest('#pz-colors')&&!e.target.closest('#pz-col'))cols.style.display='none';if(!e.target.closest('#pz-aimenu')&&!e.target.closest('#pz-ai'))aimenu.style.display='none';}});
// ---- „Popraw z AI”: only the written part goes (not the signature, not the quoted message);
// pictures travel as [[obrazek-N]] and come back to their places; the field waits meanwhile
const aibtn=document.getElementById('pz-ai'),undo=document.getElementById('pz-undo'),aimenu=document.getElementById('pz-aimenu'),toast=document.getElementById('pz-toast');
let aiBusy=false,aiBefore=null,aiImgs=[],toastT=0;
function isTail(n){{return n.nodeType===1&&(n.classList.contains('pz-sig')||n.classList.contains('pz-quote'));}}
function ownNodes(){{const out=[];for(const n of Array.from(ed.childNodes)){{if(isTail(n))break;if(!isStyle(n))out.push(n);}}return out;}}
function ownHtml(){{const d=document.createElement('div');ownNodes().forEach(n=>d.appendChild(n.cloneNode(true)));return d;}}
function clean(root){{root.querySelectorAll('script,style,iframe,object,embed,link,meta').forEach(x=>x.remove());root.querySelectorAll('*').forEach(el=>{{for(const a of Array.from(el.attributes)){{if(/^on/i.test(a.name)||(/^(href|src)$/i.test(a.name)&&/^\s*javascript:/i.test(a.value)))el.removeAttribute(a.name);}}}});}}
function setOwn(h){{ownNodes().forEach(n=>n.remove());const t=document.createElement('template');t.innerHTML=h;clean(t.content);const anchor=Array.from(ed.childNodes).find(isTail)||null;ed.insertBefore(t.content,anchor);
 if(anchor){{const p=anchor.previousSibling;const empty=p&&p.nodeType===1&&p.tagName==='DIV'&&!p.textContent.trim()&&!p.querySelector('img');if(!empty)ed.insertBefore(Object.assign(document.createElement('div'),{{innerHTML:'<br>'}}),anchor);}}}}
function say(m){{toast.textContent=m;toast.style.display='block';clearTimeout(toastT);toastT=setTimeout(()=>{{toast.style.display='none';}},8000);}}
function busy(on){{aiBusy=on;ed.contentEditable=on?'false':'true';aibtn.classList.toggle('busy',on);aibtn.textContent=on?'{t_ai_busy}':'{t_ai}';}}
aibtn.addEventListener('click',()=>{{if(aiBusy)return;if(aimenu.style.display==='flex'){{aimenu.style.display='none';return;}}const r=aibtn.getBoundingClientRect();aimenu.style.left=Math.min(r.left,innerWidth-280)+'px';aimenu.style.top=(r.bottom+4)+'px';aimenu.style.display='flex';}});
aimenu.addEventListener('click',e=>{{const it=e.target.closest('.it');if(!it)return;aimenu.style.display='none';
 aimenu.querySelectorAll('.ck').forEach(c=>c.textContent='');it.querySelector('.ck').textContent='✓';
 const d=ownHtml();if(d.querySelector('.pz-sig,.pz-quote,.pz-quote-head,.pz-unverified')){{say('{t_ai_protected}');return;}}
 d.querySelectorAll('style').forEach(n=>n.remove());
 if(!d.innerText.trim()){{say('{t_ai_empty}');return;}}
 aiBefore=d.innerHTML;aiImgs=[];d.querySelectorAll('img').forEach((im,i)=>{{im.classList.remove('pz-sel');aiImgs.push(im.outerHTML);im.replaceWith('[['+'obrazek-'+(i+1)+']]');}});
 toast.style.display='none';select(null);busy(true);Q.push({{t:'ai',style:it.dataset.s,html:d.innerHTML}});}});
const img=n=>aiImgs[Number(n)-1]||'';
window.pzAiDone=function(h){{busy(false);
 h=h.replace(/<img\b[^>]*>/gi,'').replace(/<p>\s*\[\[obrazek-(\d+)\]\]\s*<\/p>/g,(_,n)=>img(n)).replace(/\[\[obrazek-(\d+)\]\]/g,(_,n)=>img(n));
 setOwn(h);undo.style.display='inline-block';sync();ed.focus();}};
window.pzAiFail=function(m){{busy(false);aiBefore=null;say('{t_ai_fail}'+m);}};
undo.addEventListener('click',()=>{{if(aiBefore!==null){{setOwn(aiBefore);aiBefore=null;sync();}}undo.style.display='none';}});
ed.addEventListener('input',()=>{{if(!aiBusy){{undo.style.display='none';aiBefore=null;}}}});
function looksMd(s){{return /(^|\n)\s{{0,3}}(#{{1,6}}\s|[-*+]\s|\d+\.\s|>\s|```)|\*\*[^*\n]+\*\*|__[^_\n]+__|\[[^\]\n]+\]\([^)\n]+\)|\|\s*:?-{{3,}}/.test(s);}}
function readImg(f){{
 if(!f)return;
 const r=new FileReader();
 r.onload=()=>post({{t:'img',data:r.result}});
 r.onerror=r.onabort=()=>post({{t:'img-error'}});
 r.onloadend=()=>{{reading--;}};
 try{{r.readAsDataURL(f);reading++;}}catch(e){{post({{t:'img-error'}});}}
}}
let linkN=0;
function shortUrl(u){{try{{const x=new URL(u);let p=x.pathname.replace(/\/$/,'');try{{p=decodeURI(p);}}catch(e){{}}const s=x.host.replace(/^www\./,'')+p;return s.length>50?s.slice(0,49)+'…':s;}}catch(e){{return u;}}}}
// the page's title in place of the short address (unless the person changed the link's words)
window.pzTitle=function(n,t){{const a=ed.querySelector('a[data-pz-t="'+n+'"]');if(!a)return;a.removeAttribute('data-pz-t');
 if(t&&a.textContent===shortUrl(a.getAttribute('href')))a.textContent=t;sync();}};
ed.addEventListener('paste',e=>{{
 if(signatureMode)return;
 // (pasting anything closes the list of people after „@”)
 if(atQ!==null)atClose();
 const cd=e.clipboardData;if(!cd)return;saveSel();
 const imgs=[...cd.items].filter(i=>i.kind==='file'&&i.type.startsWith('image/'));
 if(imgs.length){{e.preventDefault();imgs.forEach(i=>readImg(i.getAsFile()));return;}}
 if(cd.getData('text/html'))return;
 const t=cd.getData('text/plain');
 // a pasted address becomes a short link (the page's title once it comes, as in Edge); over
 // selected words, those words become the link
 const u=t&&t.trim();
 if(u&&/^https?:\/\/\S+$/i.test(u)){{e.preventDefault();
  if(!getSelection().isCollapsed){{document.execCommand('createLink',false,u);return;}}
  const n=++linkN,a=document.createElement('a');a.href=u;a.dataset.pzT=n;a.textContent=shortUrl(u);
  document.execCommand('insertHTML',false,a.outerHTML+'&nbsp;');post({{t:'link',url:u,n:n}});return;}}
 if(t&&looksMd(t)){{e.preventDefault();post({{t:'md',text:t}});return;}}
 if(t){{e.preventDefault();atPaste=true;try{{document.execCommand('insertText',false,t);}}finally{{atPaste=false;}}}}
}});
document.addEventListener('dragover',e=>e.preventDefault());
document.addEventListener('drop',e=>{{
 e.preventDefault();const fs=[...((e.dataTransfer&&e.dataTransfer.files)||[])].filter(f=>f.type.startsWith('image/'));
 if(!fs.length)return;
 let r=document.caretRangeFromPoint?document.caretRangeFromPoint(e.clientX,e.clientY):null;
 if(r&&ed.contains(r.startContainer)){{saved=r;}}
 fs.forEach(readImg);
}});
let sel=null;
function select(img){{if(sel)sel.classList.remove('pz-sel');sel=img;if(img)img.classList.add('pz-sel');place();showLink();}}
ed.addEventListener('click',e=>{{select(e.target.tagName==='IMG'?e.target:null);}});
function place(){{
 if(!sel||!document.body.contains(sel)){{box.style.display='none';handle.style.display='none';sel=null;return;}}
 const r=sel.getBoundingClientRect(),x=scrollX,y=scrollY;
 box.style.display='flex';
 const top=r.top>80?r.top+y-40:r.bottom+y+6;
 box.style.left=Math.max(4,r.left+x)+'px';box.style.top=top+'px';
 handle.style.display='block';handle.style.left=(r.right+x-8)+'px';handle.style.top=(r.bottom+y-8)+'px';
 document.getElementById('pz-w').textContent=Math.round(r.width)+' px';
}}
window.addEventListener('scroll',place);window.addEventListener('resize',place);
function setW(w){{if(!sel)return;w=Math.max(1,Math.round(w));sel.setAttribute('width',w);sel.removeAttribute('height');sel.style.width=w+'px';sel.style.height='auto';place();sync();}}
box.addEventListener('mousedown',e=>e.preventDefault());
box.addEventListener('click',e=>{{
 const b=e.target.closest('button');if(!b||!sel)return;const w=sel.getBoundingClientRect().width;
 if(b.dataset.w==='-')setW(w*0.8);else if(b.dataset.w==='+')setW(w*1.25);
 else if(b.dataset.w==='fit')setW(Math.min(sel.naturalWidth||w,fitWidth()));
 else if(b.dataset.w==='orig')setW(sel.naturalWidth||w);
 else if(b.dataset.w==='del'){{sel.remove();select(null);sync();}}
}});
let drag=null;
handle.addEventListener('mousedown',e=>{{e.preventDefault();if(sel)drag={{x:e.clientX,w:sel.getBoundingClientRect().width}};}});
document.addEventListener('mousemove',e=>{{if(drag)setW(drag.w+(e.clientX-drag.x));}});
document.addEventListener('mouseup',()=>{{drag=null;}});
ed.addEventListener('keydown',e=>{{if(sel&&(e.key==='Delete'||e.key==='Backspace')){{e.preventDefault();sel.remove();select(null);sync();}}}});
// ---- a link under the cursor: its address shown under it, to change or to take off (its words
// are edited as any text)
// (the last of that name: an id in a quoted email comes before it and must not take its place)
const abox=[...document.querySelectorAll('#pz-a')].pop(),ahref=abox.querySelector('#pz-ah');
// (the link the whole selection is in, whichever way it was made; none when it crosses its edge)
function linkAt(){{const s=getSelection();if(!s.rangeCount)return null;let n=s.getRangeAt(0).commonAncestorContainer;if(n.nodeType===3)n=n.parentNode;const a=n.closest?n.closest('a'):null;return a&&ed.contains(a)?a:null;}}
// a new address for link `a` (empty: the link taken off, its words kept), by the editor's own
// commands, so Ctrl+Z takes it back
function setLink(a,u){{const r=document.createRange();r.selectNodeContents(a);const s=getSelection();s.removeAllRanges();s.addRange(r);
 document.execCommand(u?'createLink':'unlink',false,u||null);s.collapseToEnd();sync();showLink();}}
let link=null;
function showLink(){{link=linkAt();if(!link||sel){{abox.style.display='none';return;}}
 ahref.textContent=link.getAttribute('href')||'';ahref.title=ahref.textContent;abox.style.display='flex';
 abox.querySelector('[data-a=cc]').style.display=/^mailto:/i.test(ahref.textContent)?'':'none';abox.style.left='0px';
 const r=link.getBoundingClientRect();abox.style.left=Math.max(4,Math.min(r.left,innerWidth-abox.offsetWidth-8)+scrollX)+'px';abox.style.top=(r.bottom+scrollY+4)+'px';}}
document.addEventListener('selectionchange',showLink);window.addEventListener('scroll',showLink);window.addEventListener('resize',showLink);
abox.addEventListener('mousedown',e=>e.preventDefault());
abox.addEventListener('click',e=>{{const b=e.target.closest('button');if(!b||!link||!ed.contains(link))return;
 // a person in a quoted mail (mailto: link) into the Cc field above
 if(b.dataset.a==='cc'){{const h=link.getAttribute('href')||'';let a='';try{{if(/^mailto:/i.test(h))a=decodeURIComponent(h.slice(7).split('?')[0]);}}catch(x){{}}if(a)post({{t:'cc',addr:a}});abox.style.display='none';return;}}
 if(b.dataset.a==='edit'){{const u=prompt('{t_link_prompt}',link.getAttribute('href')||'');if(u!==null)setLink(link,u.trim());}}
 else setLink(link,'');}});
// ---- „@” and the start of a name: people from the address book and the mailbox, the list
// narrowing with each key; the one chosen goes into the text (a mailto: link) and to "Do". The rows
// are in a closed shadow tree: the styles of a quoted mail (same page) cannot change what they say
const at=document.createElement('div');at.id='pz-at';document.body.appendChild(at);const atS=at.attachShadow({{mode:'closed'}});
const AT_CSS=".it{{all:initial;display:block;padding:4px 8px;border-radius:6px;cursor:pointer}}.it:hover{{background:#f3f5f8}}.it.on{{background:#e3ebf7;box-shadow:inset 3px 0 #1e6fd9}}.n,.s{{display:block;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;font-family:system-ui,sans-serif}}.n{{font-size:13px;color:#222}}.s{{font-size:11.5px;color:#777}}";
// (atLQ: what the list shown was found for; a list for an older query picks nothing. atOff: the
// „@” whose list was closed by hand, it stays closed. atPaste: text being pasted, which never
// opens the list. The rows inherit nothing (all:initial) and use a generic font: a quoted mail's
// styles and @font-face cannot redraw the names)
let atQ=null,atR=null,atL=[],atLQ=null,atI=0,atOff=null,atPaste=false;
// (the person chosen in the list, said to a screen reader)
const atLive=document.createElement('div');atLive.setAttribute('aria-live','polite');atLive.style.cssText='position:fixed;left:-10000px;top:0;width:1px;height:1px;overflow:hidden';document.body.appendChild(atLive);
// the „@…” just before the cursor (not inside a word, a link, the signature or the quoted mail)
function atFind(){{if(signatureMode)return null;const s=getSelection();if(!s.rangeCount||!s.isCollapsed)return null;const n=s.anchorNode;
 if(!n||n.nodeType!==3||!ed.contains(n)||n.parentNode.closest('a,.pz-sig,.pz-quote'))return null;
 const m=/(^|[\s(])@([^\s@<>,;]{{0,40}})$/.exec(n.data.slice(0,s.anchorOffset));if(!m)return null;
 // (not with the cursor inside the word after „@”: what follows it would be left over; a full stop
 // or a bracket after it is fine)
 // shortcut: only this piece of text is looked at; a word going on in the next formatted piece
 // ("@e|<b>va</b>") is left over after the link, look across pieces if that turns up
 if(/^[\p{{L}}\p{{N}}_@-]/u.test(n.data.slice(s.anchorOffset)))return null;
 // (at the start of this piece of text: what comes just before it in the line, e.g. „user<b>@firma”,
 // must not be a word; a new line, a block or a picture before it is fine; empty pieces are skipped)
 if(!m[1]){{const blk=x=>x.nodeType===1&&/^(DIV|P|LI|UL|OL|H[1-6]|BLOCKQUOTE|PRE|TABLE|TR|TD|TH|BR)$/.test(x.nodeName);let x=n;
  for(;;){{while(x!==ed&&!x.previousSibling&&!blk(x.parentNode))x=x.parentNode;x=x===ed?null:x.previousSibling;
   while(x&&!blk(x)&&x.lastChild)x=x.lastChild;if(!x||!(x.nodeType===3?!x.data:!blk(x)&&x.nodeName!=='IMG'))break;}}
  if(x&&x.nodeType===3&&/[^\s(]$/.test(x.data))return null;}}
 const r=document.createRange();r.setStart(n,s.anchorOffset-m[2].length-1);r.setEnd(n,s.anchorOffset);return {{q:m[2],r:r}};}}
function atClose(off){{if(off&&atR)atOff={{n:atR.startContainer,o:atR.startOffset}};at.style.display='none';atLive.textContent='';atQ=null;atR=null;atL=[];atLQ=null;}}
// the cursor is still at this „@” with this query (whatever events are still on their way)
function atHere(){{const f=atFind();return !!f&&!!atR&&f.q===atQ&&f.r.startContainer===atR.startContainer&&f.r.startOffset===atR.startOffset;}}
// typing opens the list (any other change of the text, e.g. pasting, closes it); moving the cursor
// only follows the same „@” or closes it (never takes it to another „@” already in the text);
// deleting follows an open one at the same „@”
function atCheck(e){{if(aiBusy)return;if(atPaste){{if(atQ!==null)atClose();return;}}const f=atFind();if(!f){{atOff=null;if(atQ!==null)atClose();return;}}
 const here=x=>!!x&&x.n===f.r.startContainer&&x.o===f.r.startOffset,same=here(atR&&{{n:atR.startContainer,o:atR.startOffset}});
 const kind=e&&e.type==='input'?e.inputType||'':'',typed=kind==='insertText'||kind==='insertCompositionText'||(same&&kind.startsWith('delete'));
 if(here(atOff)||(!typed&&(atQ===null||!same||kind!==''))){{if(atQ!==null)atClose();return;}}
 atR=f.r;
 // (the query behind a fixed letter: a path piece "." or ".." would be cut out of the address)
 if(f.q!==atQ){{atQ=f.q;atLive.textContent='';try{{location.href='pzat://q/x'+encodeURIComponent(f.q)}}catch(e){{}}}}}}
function atDraw(){{atS.textContent='';const st=document.createElement('style');st.textContent=AT_CSS;atS.appendChild(st);atL.forEach((c,i)=>{{const d=document.createElement('div');d.className='it'+(i===atI?' on':'');
  const a=document.createElement('div');a.className='n';a.textContent=c.n;const b=document.createElement('div');b.className='s';b.textContent=c.s;d.append(a,b);
  // (chosen when the button comes up over the row: moving away first lets go)
  d.addEventListener('mousedown',e=>e.preventDefault());d.addEventListener('click',e=>{{if(e.button===0)atPick(i);}});atS.appendChild(d);}});
 // under the cursor, or over it when there is more room there; never taller than the room (it scrolls)
 at.style.display='block';at.style.maxHeight='';const r=atR.getBoundingClientRect(),below=innerHeight-r.bottom-8,above=r.top-8,up=at.offsetHeight>below&&above>below;
 at.style.maxHeight=Math.max(60,up?above:below)+'px';const h=at.offsetHeight,w=at.offsetWidth;
 at.style.left=Math.max(4,Math.min(r.left,innerWidth-w-8))+'px';at.style.top=(up?r.top-h-4:r.bottom+4)+'px';const on=atS.querySelectorAll('.it')[atI];if(on)on.scrollIntoView({{block:'nearest'}});
 const c=atLQ===atQ&&atL[atI],t=c?c.n+', '+c.s:'';if(atLive.textContent!==t)atLive.textContent=t;}}
// the list is really there to be seen (a quoted mail's styles could hide it, move it away, shrink
// it or draw over it from its own ::before / ::after)
// shortcut: these checks catch the ways found so far; a quoted mail's styles still reach the whole
// editor page (also its toolbar); scoping them to the quote is the real fix if more turn up
function atShown(){{if(at.style.display!=='block'||!at.checkVisibility({{opacityProperty:true,visibilityProperty:true}}))return false;
 const cs=getComputedStyle(at);if(cs.filter!=='none'||cs.transform!=='none'||cs.zoom!=='1'||cs.clipPath!=='none')return false;
 if(['::before','::after'].some(p=>getComputedStyle(at,p).content!=='none'))return false;const r=at.getBoundingClientRect();return r.width>0&&r.height>0&&r.right>0&&r.bottom>0&&r.left<innerWidth&&r.top<innerHeight;}}
// (just „@”: nothing is chosen yet, so Enter still starts a new line; a new answer for the query
// already shown keeps the person chosen there, or chooses nobody when they are gone)
window.pzAt=function(q,list){{if(q!==atQ||!atR)return;const was=q===atLQ&&atL[atI];atI=q===''?-1:q!==atLQ?0:was?list.findIndex(c=>c.h===was.h&&c.n===was.n):-1;
 atL=list;atLQ=q;if(list.length)atDraw();else{{at.style.display='none';atLive.textContent='';}}}};
function atPick(i){{const c=atL[i];if(!c||!atR||atLQ!==atQ||!ed.contains(atR.startContainer))return;if(!atHere()){{atClose();return;}}const s=getSelection();s.removeAllRanges();s.addRange(atR);
 // (as in eM Client: a short „@First L.” on a grey tag, the address only in the link and in "Do";
 // „Last, First” is read the other way round (not „Smith, Jr.”), the surname is the last word; a group
 // by its name, someone without a name by the address)
 const a=document.createElement('a');a.href='mailto:'+c.h.split(',').map(x=>encodeURIComponent(x).replace(/%40/g,'@')).join(',');
 // (no direction marks from the name: a cut one would turn the rest of the line round)
 const sfx=/^(jr|sr|i{{1,3}}|iv|ph\.?d|md)\.?$/i,nf=c.n.normalize('NFC').replace(/[\u061C\u200E\u200F\u202A-\u202E\u2066-\u2069]/g,'').trim(),cm=nf.indexOf(','),rev=cm>0&&!nf.slice(cm+1).split(',').every(x=>sfx.test(x.trim())),base=rev?nf.slice(cm+1):cm>0?nf.slice(0,cm):nf;
 const fw=base.trim().split(/[\s,;]+/).filter(Boolean);while(fw.length>2&&sfx.test(fw[fw.length-1]))fw.pop();const ln=rev?nf.slice(0,cm).trim():fw.length>1?fw[fw.length-1]:'';
 const ini=ln?[...new Intl.Segmenter().segment(ln)][0].segment:'';
 // (no name: the address exactly as it is sent)
 a.textContent='@'+(!c.n.trim()||c.n.trim().toLowerCase()===c.h.toLowerCase()?c.h:c.g||!fw.length?nf||c.h:fw[0]+(ini?' '+ini+'.':''));a.style.cssText='background:#e6e6e6!important;color:#222!important;text-decoration:none;border-radius:3px;padding:1px 3px';
 document.execCommand('insertHTML',false,a.outerHTML+'&nbsp;');
 post({{t:'to',addr:c.h}});atClose();sync();}}
ed.addEventListener('keydown',e=>{{if(e.shiftKey||e.ctrlKey||e.altKey||e.metaKey||e.isComposing)return;
 // (Esc also before the first list came: it does not open afterwards)
 if(e.key==='Escape'&&atQ!==null){{e.preventDefault();atClose(true);return;}}
 if(!atShown())return;const n=atL.length;
 // (a list not yet for what is typed now picks nothing: a key on it is used up, Enter only passes
 // through when just „@” is left; press it again once the list came)
 if(e.key==='ArrowDown'||e.key==='ArrowUp'){{e.preventDefault();if(atLQ!==atQ)return;atI=e.key==='ArrowDown'?(atI+1)%n:(atI<=0?n-1:atI-1);atDraw();}}
 else if(e.key==='Enter'||e.key==='Tab'){{
  if(!atHere()){{atClose();return;}}
  const fresh=atLQ===atQ;if(fresh?atI<0:atQ===''){{atClose(true);return;}}e.preventDefault();if(fresh)atPick(atI);}}}},true);
ed.addEventListener('input',atCheck);document.addEventListener('selectionchange',atCheck);ed.addEventListener('blur',()=>atClose());
// ---- Markdown as it is typed: **bold** (or __bold__), *italic* (or _italic_), ~~struck~~ and `code`
// once the closing mark is typed; the opening mark only at a line's start, after a space or an opening
// bracket or quote, not in a word with : / . or @ (an address, a path) and not in an unclosed `code`
// (so snake_case, file names and links stay). „# ”, „## ”, „### ”, „- ”, „* ”, „1. ” and „> ” at a
// line's start make a heading, a list or a quote. Ctrl+Z gives the marks back (on a line: before its format).
const MD=[[/(^|[\s(\[{{"'„«])`([^`\s](?:[^`]*[^`\s])?)`$/u,'code'],[/(^|[\s(\[{{"'„«])\*\*([^*\s](?:[^*]*[^*\s\\])?)\*\*$/u,'strong'],[/(^|[\s(\[{{"'„«])__([^_\s](?:[^_]*[^_\s\\])?)__$/u,'strong'],
 [/(^|[\s(\[{{"'„«])~~([^~\s](?:[^~]*[^~\s\\])?)~~$/u,'s'],[/(^|[\s(\[{{"'„«])\*([^*\s](?:[^*]*[^*\s\\])?)\*$/u,'em'],[/(^|[\s(\[{{"'„«])_([^_\s](?:[^_]*[^_\s\\])?)_$/u,'em']];
const MDB=[[/^#\s$/,'formatBlock','h1'],[/^##\s$/,'formatBlock','h2'],[/^###\s$/,'formatBlock','h3'],[/^[-*]\s$/,'insertUnorderedList'],[/^1\.\s$/,'insertOrderedList'],[/^>\s$/,'formatBlock','blockquote']];
// (the marks the last conversion took off, and the invisible spaces conversions put in)
let mdLast=null;const zws=new WeakSet();
// (the text next to node n on its line, before it or after it; '' at the line's edge)
const BLK=/^(BR|DIV|P|UL|OL|LI|H[1-6]|BLOCKQUOTE|PRE|TABLE|TR|TD|TH|IMG)$/;
function near(n,back){{for(;;){{const p=back?n.previousSibling:n.nextSibling;
 if(p){{if(BLK.test(p.nodeName))return '';if(p.textContent)return p.textContent;n=p;continue;}}n=n.parentNode;if(n===ed||BLK.test(n.nodeName))return '';}}}}
function mdType(){{const s=getSelection();if(!s.rangeCount||!s.isCollapsed)return;const n=s.anchorNode,o=s.anchorOffset;
 if(n.nodeType!==3||!ed.contains(n)||n.parentNode.closest('code,pre,a,.pz-sig,.pz-quote')||!ownNodes().some(x=>x===n||x.contains(n)))return;
 const t=n.data.slice(0,o),r=document.createRange();
 if(!/^[\p{{L}}\p{{N}}\p{{M}}]/u.test(n.data.slice(o)||near(n,false)))for(const [re,tag] of MD){{const m=t.match(re);if(!m)continue;const a=m.index+m[1].length,pre=t.slice(0,a);
  // (no letter inside, as in *.* or *_*, is no formatting; a node's start is a word's start only after a space)
  if(tag!=='code'&&!/[\p{{L}}\p{{N}}]/u.test(m[2]))return;if(!a&&/[^\s(\[{{"'„«]$/u.test(near(n,true)))return;
  const tok=(/\s/.test(pre)?pre:near(n,true)+pre).match(/\S*$/)[0];if(/[:\/.@]/.test(tok)||(tag!=='code'&&/(^|[\s(\[{{"'„«])`[^`]*$/u.test(pre)))return;
  r.setStart(n,a);r.setEnd(n,o);s.removeAllRanges();s.addRange(r);mdLast=t.slice(a);
  // (the invisible space after it: the editor would carry on typing inside the formatted word)
  const x=document.createElement(tag);x.textContent=m[2];document.execCommand('insertHTML',false,x.outerHTML+ZW);
  const z=getSelection().anchorNode;if(z&&z.nodeType===3)zws.add(z);return;}}
 const p=n.previousSibling,b=n.parentNode;
 if((p&&!/^(BR|DIV|P)$/.test(p.nodeName))||!(b===ed||/^(DIV|P)$/.test(b.nodeName))||b.closest('li,h1,h2,h3,h4,h5,h6,blockquote'))return;
 for(const [re,cmd,v] of MDB){{if(!re.test(t))continue;
  // (the line's format first, then the marks taken off, so Ctrl+Z brings the marks back first; the
  // cursor may move meanwhile, so the marks are looked for at the start of the new block)
  document.execCommand(cmd,false,v||null);const c=s.anchorNode,w=c&&(c.nodeType===3?c.parentNode:c).closest('li,h1,h2,h3,blockquote'),f=w&&ed.contains(w)?document.createTreeWalker(w,NodeFilter.SHOW_TEXT).nextNode():null;
  if(f&&re.test(f.data.slice(0,t.length))){{r.setStart(f,0);r.setEnd(f,t.length);s.removeAllRanges();s.addRange(r);mdLast=r.toString();document.execCommand('delete');}}return;}}}}
// (after the typing is done: the editor runs no command from inside another one, as when typing
// is done by execCommand; a dead key such as ~ ends a composition instead)
ed.addEventListener('input',e=>{{if(e.inputType==='insertText'&&!atPaste&&!aiBusy&&!e.isComposing&&(!e.data||/[*_~`\s]$/.test(e.data)))queueMicrotask(mdType);}});
ed.addEventListener('compositionend',e=>{{if(!aiBusy&&/[*_~`]$/.test(e.data||''))queueMicrotask(mdType);}});
// (Ctrl+Z on a conversion selects the marks it gives back, and the next key would replace them)
ed.addEventListener('input',e=>{{if(e.inputType!=='historyUndo')return;const s=getSelection();if(!s.isCollapsed&&s.toString()===mdLast)s.collapseToEnd();}});
// (Backspace right after an invisible space put in by a conversion takes the letter before it, Delete
// right before it the letter after it)
ed.addEventListener('keydown',e=>{{if(e.ctrlKey||e.altKey||e.metaKey)return;const s=getSelection(),n=s.anchorNode,o=s.anchorOffset;if(!s.isCollapsed||!zws.has(n))return;
 if(e.key==='Backspace'&&o>0&&n.data[o-1]===ZW)s.collapse(n,o-1);else if(e.key==='Delete'&&n.data[o]===ZW)s.collapse(n,o+1);}});
window.addEventListener('scroll',()=>{{if(at.style.display==='block')atDraw();}});window.addEventListener('resize',()=>{{if(at.style.display==='block')atDraw();}});
{signature_js}
window.addEventListener('load',()=>{{sync();if(saved)return;const r=document.createRange();r.setStart(ed,0);r.collapse(true);saved=r;}});
}})();
</script></body></html>"##,
        content = if signature.is_some() { "" } else { content },
        signature_mode = signature.is_some(),
        images = if std::env::var_os("POCZTA_OFFLINE").is_some() {
            "; default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'"
        } else if signature.is_some() && crate::unseen() {
            "; img-src file: data:"
        } else {
            ""
        },
        signature_css = match signature {
            Some(false) => "#pz-bar,#pz-img,#pz-handle,#pz-a{display:none!important} #pz-ed[contenteditable=false]{padding:8px;min-height:0;opacity:1;cursor:auto;pointer-events:none}",
            Some(true) => "#pz-ai,#pz-undo,#pz-bar .hint,#pz-a [data-a=cc]{display:none!important} #pz-ed{padding:10px;min-height:calc(100vh - 40px)}",
            None => "",
        },
        signature_js = signature.map(|editable| {
            let initial = serde_json::json!(content).to_string().replace('<', "\\u003c");
            let error = serde_json::json!(t!("ui.settings.account.signature_paste_photo").to_string());
            format!("const initialSignature={initial},editableSignature={editable},photoError={error};\n{}", include_str!("signature_editor.js"))
        }).unwrap_or_default(),
        nonce = nonce,
        // the texts of the page (made when the window opens: a language switch reaches new windows)
        t_bold = t!("compose.view.bold"),
        t_italic = t!("compose.view.italic"),
        t_underline = t!("compose.page.underline"),
        t_strike = t!("compose.view.strike"),
        t_smaller = t!("compose.view.smaller"),
        t_larger = t!("compose.view.larger"),
        t_colour = t!("compose.view.colour"),
        t_heading = t!("compose.view.heading"),
        t_list = t!("compose.view.list"),
        t_numbered = t!("compose.page.numbered"),
        t_link = t!("compose.page.link"),
        t_clear = t!("compose.page.clear"),
        t_ai_tip = t!("compose.page.ai_tip"),
        t_ai = t!("compose.page.ai"),
        t_ai_busy = t!("compose.page.ai_busy"),
        t_ai_style = t!("compose.page.ai_style"),
        t_ai_empty = t!("compose.page.ai_empty"),
        t_ai_protected = t!("compose.page.ai_protected"),
        t_ai_fail = t!("compose.page.ai_fail"),
        t_undo_tip = t!("compose.page.undo_tip"),
        t_undo = t!("compose.page.undo"),
        t_hint = t!("compose.page.hint"),
        t_drop = t!("compose.page.drop"),
        t_drop_note = t!("compose.page.drop_note"),
        t_pic_smaller = t!("compose.view.pic_smaller"),
        t_pic_larger = t!("compose.view.pic_larger"),
        t_pic_fit_tip = t!("compose.page.pic_fit_tip"),
        t_pic_fit = t!("compose.page.pic_fit"),
        t_pic_orig = t!("compose.page.pic_orig"),
        t_pic_remove = t!("compose.view.pic_remove"),
        t_drag = t!("compose.page.drag"),
        t_link_prompt = t!("compose.page.link_prompt"),
        t_link_cc = t!("compose.page.link_cc"),
        t_link_edit = t!("compose.page.link_edit"),
        t_link_remove = t!("compose.page.link_remove"),
        maxw = crate::rich::DEFAULT_WIDTH,
        aimenu = if signature.is_some() { String::new() } else {
            let last = crate::ai::load().style;
            crate::ai::STYLES
                .iter()
                .map(|(k, _)| {
                    let tick = if *k == last { "✓" } else { "" };
                    format!("<div class=\"it\" data-s=\"{k}\"><span class=\"ck\">{tick}</span><span><span class=\"l\" style=\"display:block\">{}</span><span class=\"h\" style=\"display:block\">{}</span></span></div>", esc(&crate::ai::style_label(k)), esc(&crate::ai::style_hint(k)))
                })
                .collect::<String>()
        },
        // dark theme: the page's colours turned around, pictures and the colour swatches back
        dark = if signature.is_none() && crate::theme::is_dark() { "html{{background:#e1e0dd!important;filter:invert(1) hue-rotate(180deg)}}img,video,picture,canvas,svg image,[style*=background-image],[background]{{filter:invert(1) hue-rotate(180deg)}}#pz-colors span{{filter:invert(1) hue-rotate(180deg)}}" } else { "" }
    )
}

/// What the writing field starts with: the text, an empty line, the signature, the quoted message.
pub fn start_content(text_html: &str, signature: Option<String>, quote: Option<String>) -> String {
    let mut s = if text_html.trim().is_empty() { "<div><br></div><div><br></div>".to_string() } else { format!("{text_html}<div><br></div>") };
    if let Some(sig) = signature {
        // the signature and the quoted message are not checked for spelling (they may be in
        // another language, and they are not being written now)
        s.push_str(&format!("<div class=\"pz-sig\" spellcheck=\"false\">{sig}</div>"));
    }
    if let Some(q) = quote {
        s.push_str(&format!("<div class=\"pz-quote\" spellcheck=\"false\">{q}</div>"));
    }
    s
}

/// The quoted (or forwarded) message as it appears under the new text.
#[allow(clippy::too_many_arguments)]
pub fn quote_html(title: &str, from: &str, to: &str, date: &str, subject: &str, html: Option<String>, text: &str) -> String {
    let head = format!(
        "<div class=\"pz-quote-head\">------ {} ------<br>{} {}<br>{} {}<br>{} {}<br>{} {}</div>",
        esc(title),
        t!("compose.original.from"),
        esc(from),
        t!("compose.original.to"),
        esc(to),
        t!("compose.original.date"),
        esc(date),
        t!("compose.original.subject"),
        esc(subject)
    );
    let body = match html {
        Some(h) => h,
        None => crate::signature::text_to_html(text),
    };
    format!("{head}<blockquote style=\"margin:0;padding-left:10px;border-left:2px solid #ccc\">{body}</blockquote>")
}
