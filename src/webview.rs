//! Formatted emails are shown with the real Edge browser engine (WebView2), placed as a
//! child window exactly over the reading pane, so they look like they do in Gmail.
//! Links open in the normal web browser. If WebView2 is missing, the app falls back to
//! its own simple reader.

use crate::model::Message;
use eframe::egui;
use wry::WebViewBuilderExtWindows;

/// The pointer on a link (or a linked picture) shows where it really goes, in the corner as
/// in Edge: wry turns that bar off, and without it a fake bank email cannot be checked.
fn show_link_targets(view: &wry::WebView) {
    #[cfg(windows)]
    unsafe {
        use wry::WebViewExtWindows;
        if let Ok(s) = view.webview().Settings() {
            let _ = s.SetIsStatusBarEnabled(true);
        }
    }
}

/// A picture (PNG) of what a browser view shows; `done` gets it (on this thread, later).
pub fn capture_png(view: &wry::WebView, done: impl FnOnce(Vec<u8>) + 'static) -> bool {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::Com::STREAM_SEEK_SET;
        use wry::WebViewExtWindows;
        let Some(stream) = windows::Win32::UI::Shell::SHCreateMemStream(None) else { return false };
        let keep = stream.clone();
        let handler = webview2_com::CapturePreviewCompletedHandler::create(Box::new(move |res| {
            if res.is_ok() {
                let _ = keep.Seek(0, STREAM_SEEK_SET, None);
                let mut bytes = Vec::new();
                let mut chunk = vec![0u8; 256 * 1024];
                loop {
                    let mut read = 0u32;
                    let _ = keep.Read(chunk.as_mut_ptr() as *mut _, chunk.len() as u32, Some(&mut read));
                    if read == 0 {
                        break;
                    }
                    bytes.extend_from_slice(&chunk[..read as usize]);
                }
                done(bytes);
            }
            Ok(())
        }));
        return view.webview().CapturePreview(webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &handler).is_ok();
    }
    #[cfg(not(windows))]
    false
}

/// A picture of the email view (PNG), taken shortly before a menu opens over it.
pub type Shot = std::sync::Arc<std::sync::Mutex<Option<(u64, Vec<u8>)>>>;

type PageKeys = (std::sync::mpsc::Sender<(u64, String)>, std::sync::mpsc::Receiver<(u64, String)>);
const DOCUMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

// Test probes can run while the current document is still parsing. Navigation
// tokens still exclude previous documents, and input is still visibility gated.
fn mail_view_message_visible(message: &str, visible: bool, test_fixture: impl FnOnce() -> bool) -> bool {
    visible || message.starts_with("elsewhere:")
        || (matches!(message, "email-script" | "email-attribute") && test_fixture())
}

fn page_message(text: &str) -> Option<(u64, &str)> {
    let (page, message) = text.split_once(':')?;
    Some((page.parse().ok()?, message))
}

pub struct MailView {
    /// the latest picture of the email shown (message id, PNG), and a picture on its way
    pub shot: Shot,
    shot_busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
    shot_at: Option<std::time::Instant>,
    /// keys pressed inside the email (Delete) come here, and wake the app
    keys: PageKeys,
    pub wake: Option<egui::Context>,
    view: Option<wry::WebView>,
    _context: Option<wry::WebContext>,
    shown: Option<u64>,
    visible: bool,
    pub failed: bool,
    last_rect: Option<egui::Rect>,
    /// The app's script confirms its own document after the DOM is ready. Navigation events
    /// alone can come from an older document or from a failed load.
    page: u64,
    ready_page: std::sync::Arc<std::sync::atomic::AtomicU64>,
    nav_at: Option<std::time::Instant>,
    reported_page: Option<u64>,
    /// since when the app is in the background (Edge keeps as little in memory as it can)
    background_since: Option<std::time::Instant>,
    /// an email wanted with no view yet: since when (the view is made a moment later)
    wanted_at: Option<std::time::Instant>,
}

impl Default for MailView {
    fn default() -> Self {
        Self { shot: Default::default(), shot_busy: Default::default(), shot_at: None, keys: std::sync::mpsc::channel(), wake: None, view: None, _context: None, shown: None, visible: false, failed: false, last_rect: None, page: 0, ready_page: Default::default(), nav_at: None, reported_page: None, background_since: None, wanted_at: None }
    }
}

/// Where a browser view goes when it should not be seen: outside the window. It is never hidden
/// (WebView2 takes the keyboard when a hidden view is shown again, see WebView2Feedback #862), it
/// is only moved away and back.
pub fn away() -> egui::Rect {
    egui::Rect::from_min_size(egui::pos2(-32000.0, -32000.0), egui::vec2(64.0, 64.0))
}

/// The folder the browser part keeps its data in: the same for every view of the app (one set
/// of settings, so the views share it). When it is in use by another copy of the app, a second
/// folder (so a view still gets made).
pub fn data_dir(second: bool) -> Option<std::path::PathBuf> {
    // (a test copy has a browser of its own, never sharing the running app's)
    let base = match std::env::var("POCZTA_DATA_DIR") {
        Ok(d) => std::path::PathBuf::from(d),
        Err(_) => crate::model::cache_dir().parent().map(|p| p.to_path_buf())?,
    };
    Some(if second { base.join(format!("webview-{}", std::process::id())) } else { base.join("webview") })
}

/// True for the error of a browser folder in use by another copy of the app.
pub fn busy(e: &str) -> bool {
    e.contains("800700AA") || e.contains("w użyciu") || e.to_lowercase().contains("in use")
}

fn bounds(r: egui::Rect) -> wry::Rect {
    wry::Rect {
        position: wry::dpi::LogicalPosition::new(r.left() as f64, r.top() as f64).into(),
        size: wry::dpi::LogicalSize::new(r.width().max(1.0) as f64, r.height().max(1.0) as f64).into(),
    }
}

/// Opens a web page or an email address in its own program (`clicked`: a phone number too).
/// Nothing else goes out: Windows would start a file, or a program by its protocol, some of
/// which run what they are given.
fn open_outside(url: &str, clicked: bool) {
    // (a test run never opens a browser on the screen of whoever uses the machine)
    if crate::unseen() || std::env::var_os("POCZTA_OFFLINE").is_some() || !web(url, clicked) {
        return;
    }
    let _ = std::process::Command::new("rundll32")
        .args(["url.dll,FileProtocolHandler", url])
        .spawn();
}

/// A web page or an email address; a phone number only when clicked (an email's own refresh
/// does not start a call).
fn web(url: &str, clicked: bool) -> bool {
    let is = |p: &str| url.get(..p.len()).is_some_and(|s| s.eq_ignore_ascii_case(p));
    is("http://") || is("https://") || is("mailto:") || (clicked && is("tel:"))
}

/// Whether `url` is the page at `path` (a view's own page), however the browser writes the
/// address (letters outside ASCII and spaces as %XX, another case of letters). A view goes to no
/// other file: an email sending it to one (a saved attachment, by a link or a refresh) would
/// leave the page that refuses its scripts.
pub(crate) fn is_page(url: &str, path: &std::path::Path) -> bool {
    let Some(rest) = url.get(..5).filter(|s| s.eq_ignore_ascii_case("file:")).map(|_| &url[5..]) else { return false };
    let b = rest.split(['#', '?']).next().unwrap_or("").as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(b.len()), 0);
    while i < b.len() {
        let hex = b.get(i + 1..i + 3).filter(|h| h.iter().all(u8::is_ascii_hexdigit)).and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match (b[i], hex) {
            (b'%', Some(v)) => {
                out.push(v);
                i += 3;
            }
            (c, _) => {
                out.push(c);
                i += 1;
            }
        }
    }
    // (file:///C:/… and file://server/share/… against C:\… and \\server\share\…)
    let key = |s: &str| s.replace('\\', "/").trim_start_matches('/').to_lowercase();
    key(&String::from_utf8_lossy(&out)) == key(&path.to_string_lossy())
}

/// The main view's page (a test copy writes into its own folder, never into the real app's page).
fn page_path() -> std::path::PathBuf {
    match std::env::var("POCZTA_DATA_DIR") {
        Ok(d) => std::path::PathBuf::from(d).join("view.html"),
        Err(_) => crate::model::cache_dir().join("view.html"),
    }
}

fn file_url(path: &std::path::Path) -> String {
    let s = path.to_string_lossy().replace('\\', "/");
    let mut out = String::from("file:///");
    for c in s.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '#' => out.push_str("%23"),
            '%' => out.push_str("%25"),
            _ => out.push(c),
        }
    }
    out
}

/// The email's HTML with its embedded pictures pointed at the cached files, links opening
/// outside, and a plain default font for text the email doesn't style itself.
/// A formatted email shown in its own window (`hwnd`), filling `rect` of it.
pub fn standalone(hwnd: isize, m: &Message, rect: egui::Rect) -> Result<(wry::WebView, wry::WebContext), String> {
    let html = prepare(m, 0).ok_or("brak wersji sformatowanej")?;
    // (one file a message: every page differs by its script's number, so a name made from the
    // content would leave a new file at each opening; a test copy writes into its own folder)
    let folder = std::env::var("POCZTA_DATA_DIR").map(std::path::PathBuf::from).unwrap_or_else(|_| crate::model::cache_dir());
    let path = folder.join(format!("reader-{}.html", m.id)).to_string_lossy().into_owned();
    std::fs::write(&path, html.as_bytes()).map_err(|e| e.to_string())?;
    let dir = data_dir(false);
    let mut context = wry::WebContext::new(dir);
    let start = file_url(std::path::Path::new(&path));
    let view = wry::WebViewBuilder::new_with_web_context(&mut context)
        .with_url(start)
        .with_bounds(bounds(rect))
        .with_background_color(if crate::theme::is_dark() { (0x1E, 0x1F, 0x22, 255) } else { (255, 255, 255, 255) }).with_theme(theme())
        // its own page only; web and mail addresses open outside
        .with_navigation_handler(move |url| {
            if is_page(&url, std::path::Path::new(&path)) || url == "about:blank" {
                return true;
            }
            open_outside(&url, false);
            false
        })
        .with_new_window_req_handler(|url, _| {
            open_outside(&url, true);
            wry::NewWindowResponse::Deny
        })
        .build_as_child(&crate::compose_view::Parent(hwnd))
        .map_err(|e| e.to_string())?;
    show_link_targets(&view);
    Ok((view, context))
}

/// A file (an attachment) shown in its own window: PDFs with the Edge viewer, pictures fitted
/// to the window, texts as they are.
pub fn file_view(hwnd: isize, path: &str, rect: egui::Rect) -> Result<(wry::WebView, wry::WebContext), String> {
    let p = std::path::Path::new(path);
    let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_lowercase();
    let url = if ["png", "jpg", "jpeg", "gif", "webp", "bmp", "svg"].contains(&ext.as_str()) {
        // a picture: centred and fitted, on a neutral background
        let page = format!(
            "<!doctype html><html><head><meta charset=utf-8><style>html,body{{margin:0;height:100%;background:#f3f4f6}}body{{display:flex;align-items:center;justify-content:center}}img{{max-width:100%;max-height:100%;object-fit:contain}}</style></head><body><img src=\"{}\"></body></html>",
            file_url(p)
        );
        file_url(std::path::Path::new(&crate::model::cache_put(page.as_bytes(), "html")))
    } else {
        file_url(p)
    };
    let dir = data_dir(false);
    let mut context = wry::WebContext::new(dir);
    let view = wry::WebViewBuilder::new_with_web_context(&mut context)
        .with_url(url)
        .with_bounds(bounds(rect))
        .with_navigation_handler(|url| {
            if url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:") {
                open_outside(&url, false);
                false
            } else {
                true
            }
        })
        .with_new_window_req_handler(|url, _| {
            open_outside(&url, true);
            wry::NewWindowResponse::Deny
        })
        .build_as_child(&crate::compose_view::Parent(hwnd))
        .map_err(|e| e.to_string())?;
    Ok((view, context))
}

/// Moves a view to `rect` of its window.
pub fn place(view: &wry::WebView, rect: egui::Rect) {
    let _ = view.set_bounds(bounds(rect));
}

/// Styles and scripts from the internet would hold the whole email back until they arrive (a
/// slow or unreachable server: a blank view for many seconds). Stylesheets are loaded after the
/// text is shown, `@import`s become such stylesheets, and scripts from outside are left out.
fn no_waiting_for_internet(html: &str) -> String {
    let lower = html.to_ascii_lowercase();
    let mut out = String::with_capacity(html.len() + 256);
    let mut late: Vec<String> = Vec::new();
    let mut i = 0;
    while i < html.len() {
        let rest = &lower[i..];
        let Some(rel) = rest.find('<') else {
            out.push_str(&html[i..]);
            break;
        };
        let at = i + rel;
        out.push_str(&html[i..at]);
        let tag_end = lower[at..].find('>').map(|e| at + e + 1).unwrap_or(html.len());
        let tag = &lower[at..tag_end];
        let remote = |t: &str| t.contains("http://") || t.contains("https://") || t.contains("=\"//") || t.contains("='//") || t.contains("=//");
        if tag.starts_with("<link") && tag.contains("stylesheet") && remote(tag) {
            // the same stylesheet, applied once it is in (not before the email shows)
            let orig = &html[at..tag_end];
            let body = orig.trim_end_matches('>').trim_end_matches('/');
            out.push_str(&format!("{body} media=\"print\" data-pz-late>"));
            i = tag_end;
            continue;
        }
        if tag.starts_with("<script") && tag.contains("src=") && remote(tag) {
            // a script from outside: left out, with its closing tag
            let close = lower[tag_end..].find("</script>").map(|e| tag_end + e + 9).unwrap_or(tag_end);
            i = close;
            continue;
        }
        if tag.starts_with("<style") {
            let close = lower[tag_end..].find("</style>").map(|e| tag_end + e).unwrap_or(html.len());
            let css = &html[tag_end..close];
            out.push_str(&html[at..tag_end]);
            if css.to_ascii_lowercase().contains("@import") {
                // "@import url(…);" from outside: taken out, loaded later as a stylesheet
                let mut kept = String::with_capacity(css.len());
                for part in css.split_inclusive(';') {
                    let t = part.trim_start();
                    let tl = t.to_ascii_lowercase();
                    if tl.starts_with("@import") && (tl.contains("http") || tl.contains("//")) {
                        let url: String = t[7..]
                            .trim()
                            .trim_start_matches("url(")
                            .trim_end_matches(';')
                            .trim()
                            .trim_end_matches(')')
                            .trim_matches(['"', '\'', ' '])
                            .to_string();
                        if !url.is_empty() && !url.contains(['<', '>', '"']) {
                            late.push(url);
                        }
                    } else {
                        kept.push_str(part);
                    }
                }
                out.push_str(&kept);
            } else {
                out.push_str(css);
            }
            i = close;
            continue;
        }
        out.push_str(&html[at..tag_end]);
        i = tag_end;
    }
    if !late.is_empty() {
        let links: String = late.iter().map(|u| format!("<link rel=\"stylesheet\" href=\"{u}\" media=\"print\" data-pz-late>")).collect();
        let lo = out.to_ascii_lowercase();
        match lo.find("</head>") {
            Some(h) => out.insert_str(h, &links),
            None => out.push_str(&links),
        }
    }
    out
}

fn prepare(m: &Message, page: u64) -> Option<String> {
    let mut html = std::fs::read_to_string(&m.html_path).ok()?;
    html = no_waiting_for_internet(&html);
    for (cid, path) in &m.inline {
        let url = file_url(std::path::Path::new(path));
        for prefix in ["cid:", "CID:", "Cid:"] {
            html = html.replace(&format!("{prefix}{cid}"), &url);
        }
    }
    // The page's own script also marks a link whose text is one web address while it opens
    // another site (the usual trick of a fake bank email): the real site is written after it,
    // and the app is told those sites ("elsewhere:<message id>:<sites>") for its warning bar.
    // shortcut: "the same site" is the last two names of the address (three for co.uk, com.pl
    // and the like), not the public suffix list; upgrade if it marks or misses real cases.
    let head = "<base target=\"_blank\"><meta name=\"color-scheme\" content=\"light\">\
        <style>html{background:#fff;color-scheme:light}\
        ::-webkit-scrollbar{width:10px;height:10px}::-webkit-scrollbar-track{background:transparent}\
        ::-webkit-scrollbar-thumb{background:#cfd3d8;border-radius:5px;border:2px solid #fff}::-webkit-scrollbar-thumb:hover{background:#aeb4bb}\
        ::-webkit-scrollbar-button{display:none;height:0;width:0}body{margin:12px 16px;font-family:'Segoe UI',Arial,sans-serif;font-size:14px;color:#222;word-wrap:break-word}\
        img{max-width:100%;height:auto}.pz-warn{color:#b45309;font:600 12px 'Segoe UI',Arial,sans-serif;white-space:nowrap}</style>\
        <script nonce=\"PZ-NONCE\">function pzSend(s){try{chrome.webview.postMessage('PZ-PAGE:'+s)}catch(e){}}\
        document.addEventListener('load',function(e){var t=e.target;\
        if(t&&t.tagName==='LINK'&&t.hasAttribute('data-pz-late'))t.media='all';},true);\
        document.addEventListener('DOMContentLoaded',function(){\
        var hs=[],site=function(h){var p=h.toLowerCase().replace(/^www\\./,'').split('.');\
        var n=p.length>2&&p[p.length-1].length===2&&/^(co|com|org|net|gov|edu|ac|or|ne|go|gob|mil|nom)$/.test(p[p.length-2])?3:2;return p.slice(-n).join('.')};\
        document.querySelectorAll('a[href]').forEach(function(a){if(!/^https?:$/.test(a.protocol))return;\
        var m=/^(https?:\\/\\/|www\\.)?((?:[a-z0-9-]+\\.)+([a-z]{2,}))(?:[\\/:?#]|$)/i.exec(a.textContent.trim());\
        if(!m||(!m[1]&&/^(pdf|docx?|xlsx?|pptx?|zip|png|jpe?g|gif|html?|txt|csv|ics|eml|exe|php|aspx?|js)$/i.test(m[3])))return;\
        if(/^[a-z-]+$/.test(a.hostname)||site(m[2])===site(a.hostname))return;\
        var w=document.createElement('span');w.className='pz-warn';w.textContent=' \\u26a0 '+a.hostname;\
        w.title='PZ-ELSEWHERE'.replace('%{host}',a.hostname);a.after(w);if(hs.indexOf(a.hostname)<0)hs.push(a.hostname);});\
        pzSend('ready');if(hs.length)pzSend('elsewhere:PZ-ID:'+hs.slice(0,5).join(' '));});\
        document.addEventListener('keydown',function(e){var t=e.target;\
        if(t&&(t.isContentEditable||/^(INPUT|TEXTAREA|SELECT)$/.test(t.tagName)))return;\
        if(e.key==='Delete'&&!e.ctrlKey&&!e.altKey&&!e.shiftKey){e.preventDefault();pzSend('delete');}},true);\
        document.addEventListener('pointerdown',function(){pzSend('clicked');},true);</script>";
    // dark theme: the email's colours turned around (light page → dark, dark text → light),
    // pictures turned back so they look as they should
    let bars = "::-webkit-scrollbar-track{background:#1e1f22}::-webkit-scrollbar-thumb{background:#4a4e55!important;border-color:#1e1f22!important}";
    let dark_css = format!("<style>html{{background:#e1e0dd!important;filter:invert(1) hue-rotate(180deg)}}img,video,picture,canvas,svg image,[style*=background-image],[background]{{filter:invert(1) hue-rotate(180deg)}}{bars}</style>");
    let nonce = crate::oauth::random_token(16);
    let head = if !crate::theme::is_dark() {
        head.to_string()
    } else if has_own_dark(&html) {
        // an email with a dark look of its own keeps its sender's colours: the browser is told
        // the page is dark (see `theme`), and nothing is turned around
        head.replace("content=\"light\"", "content=\"dark\"").replace("html{background:#fff;color-scheme:light}", "html{background:#1e1f22;color-scheme:dark}").replace("color:#222;", "color:#e1e0dd;") + &format!("<style>{bars}.pz-warn{{color:#f59e0b}}</style>")
    } else {
        format!("{head}{dark_css}")
    }
    .replace("PZ-NONCE", &nonce)
    .replace("PZ-PAGE", &page.to_string())
    .replace("PZ-ID", &m.id.to_string())
    .replace("PZ-ELSEWHERE", &t!("mail.reading.link_goes_elsewhere", host = "%{host}").replace('\\', "\\\\").replace('\'', "\\'"));
    // (ahead of the email's own <head>, which the browser then joins to it: a "<head>" written
    // inside a comment can no longer swallow the app's script)
    only_own_script(&mut html, &nonce, &head, std::env::var_os("POCZTA_OFFLINE").is_some());
    Some(html)
}

/// Whether the email brings a dark look of its own (styles for `prefers-color-scheme: dark`).
fn has_own_dark(html: &str) -> bool {
    let lower = html.to_ascii_lowercase();
    lower.match_indices("prefers-color-scheme").any(|(i, _)| lower[i + 20..].trim_start_matches([':', ' ']).starts_with("dark"))
}

/// What the browser tells emails about light and dark: the app's theme, not Windows' own.
fn theme() -> wry::Theme {
    if crate::theme::is_dark() {
        wry::Theme::Dark
    } else {
        wry::Theme::Light
    }
}

/// Nothing in an email runs: its scripts, `onclick=`-like attributes and `javascript:` links are
/// refused by the browser, and so are frames and plug-ins. Only the app's own script may run
/// (it carries `nonce`, a number made anew for every page, which an email cannot know). `head`
/// (the app's own styles and script) goes in right after the rule.
fn only_own_script(html: &mut String, nonce: &str, head: &str, offline: bool) {
    // File URLs can also address Windows network shares.
    let offline_rules = if offline {
        "; default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'"
    } else {
        ""
    };
    let rule = format!("<meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\" content=\"script-src 'nonce-{nonce}'; object-src 'none'; frame-src 'none'{offline_rules}\">");
    // The rule holds for what comes after it, so it is the very first thing of the page, before
    // anything of the email (however its comments end), and it says the page is UTF-8 before
    // the email can say otherwise. Only the email's own doctype goes ahead of it, copied there
    // (the one written later is then ignored): a tag before the doctype would change how the
    // page is laid out. The doctype counts when only blanks and comments stand before it, and
    // only a short one in plain letters is copied.
    if html.starts_with('\u{feff}') {
        html.remove(0);
    }
    let lower = html.to_ascii_lowercase();
    let mut at = 0;
    loop {
        at = lower.len() - lower[at..].trim_start_matches([' ', '\t', '\r', '\n']).len();
        // (an XML prolog "<?xml …?>" is read by the browser as a comment up to its first ">")
        let end = if lower[at..].starts_with("<!--") {
            "-->"
        } else if lower[at..].starts_with("<?") {
            ">"
        } else {
            break;
        };
        match lower[at..].find(end) {
            Some(e) => at += e + end.len(),
            None => break,
        }
    }
    let doctype = lower[at..]
        .starts_with("<!doctype")
        .then(|| lower[at..].find('>').map(|e| &html[at..at + e + 1]))
        .flatten()
        .filter(|d| d.len() <= 200 && d.bytes().all(|b| (b' '..=b'~').contains(&b) || matches!(b, b'\t' | b'\r' | b'\n')));
    // (a bare piece of HTML is laid out as a modern page, as it was when the app wrapped it)
    let doctype = doctype.map(str::to_string).unwrap_or_else(|| if lower.contains("<html") { String::new() } else { "<!doctype html>".into() });
    html.insert_str(0, &format!("{doctype}{rule}{head}"));
}

impl MailView {
    /// The app went to the background (minimized, in the tray) or came back. In the background
    /// Edge lets go of what it can (its own low-memory mode); back in front, normal again.
    pub fn set_background(&mut self, on: bool) {
        self.background_since = on.then(std::time::Instant::now);
        #[cfg(windows)]
        if let Some(v) = &self.view {
            use webview2_com::Microsoft::Web::WebView2::Win32::{ICoreWebView2_19, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW, COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL};
            use windows::core::Interface;
            use wry::WebViewExtWindows;
            let level = if on { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_LOW } else { COREWEBVIEW2_MEMORY_USAGE_TARGET_LEVEL_NORMAL };
            // (an Edge older than this setting: nothing done)
            if let Ok(w) = v.webview().cast::<ICoreWebView2_19>() {
                let _ = unsafe { w.SetMemoryUsageTargetLevel(level) };
            }
        }
    }

    pub fn in_background(&self) -> bool {
        self.background_since.is_some()
    }

    /// Shows `want` (message and where to draw it) or hides the view when `want` is None.
    /// Starts the browser view ahead of time (hidden), so the first formatted email shows at once.
    pub fn prepare(&mut self, frame: &eframe::Frame) {
        if self.view.is_none() && !self.failed {
            self.build(frame, egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::splat(10.0)));
        }
    }

    fn build(&mut self, frame: &eframe::Frame, rect: egui::Rect) {
        let started = std::time::Instant::now();
        let _ = rect;
        let mut built = self.build_in(frame, data_dir(false));
        if built.as_ref().is_err_and(|e| busy(e)) {
            crate::diag::log("startup: browser folder in use by another copy of the app, using a second one");
            built = self.build_in(frame, data_dir(true));
        }
        match built {
            Ok((v, context)) => {
                crate::diag::took("startup: browser view for formatted mail", started, "");
                self.view = Some(v);
                self._context = Some(context);
            }
            Err(e) => {
                crate::diag::log(format!("email view: browser not available ({e})"));
                self.failed = true;
            }
        }
    }

    fn build_in(&mut self, frame: &eframe::Frame, dir: Option<std::path::PathBuf>) -> Result<(wry::WebView, wry::WebContext), String> {
        let mut context = wry::WebContext::new(dir);
        let (keys, wake) = (self.keys.0.clone(), self.wake.clone());
        let page = page_path();
        let page2 = page.clone();
        let offline = std::env::var_os("POCZTA_OFFLINE").is_some();
        let ready_page = self.ready_page.clone();
        let built = wry::WebViewBuilder::new_with_web_context(&mut context)
            // made shown but outside the window (never hidden: see `away`)
            .with_bounds(bounds(away()))
            .with_visible(true)
            // the keyboard stays with the message list until the email itself is clicked
            .with_focused(false)
            .with_background_color(if crate::theme::is_dark() { (0x1E, 0x1F, 0x22, 255) } else { (255, 255, 255, 255) }).with_theme(theme())
            // its own page only; web and mail addresses open outside, the rest goes nowhere (an
            // email's link or refresh to another file or to another program's protocol)
            .with_navigation_handler(move |url| {
                if is_page(&url, &page) || url == "about:blank" {
                    return true;
                }
                if offline {
                    return false;
                }
                if web(&url, false) {
                    open_outside(&url, false);
                } else {
                    crate::diag::log(format!("email view: refused to go to a {}: address", url.split(':').next().unwrap_or("")));
                }
                false
            })
            .with_new_window_req_handler(move |url, _| {
                if !offline {
                    open_outside(&url, true);
                }
                wry::NewWindowResponse::Deny
            })
            .build_as_child(frame)
            .map_err(|e| e.to_string())?;
        show_link_targets(&built);
        // A key pressed inside the email (see the page's little script) comes as a message only
        // a script on the page can send, and the email's own scripts are refused (an address
        // the email could write itself, `poczta-key://delete` in a link or a refresh, deleted
        // mail). Read here, not through wry, which drops messages from file:// pages.
        #[cfg(windows)]
        unsafe {
            use windows::core::PWSTR;
            use wry::WebViewExtWindows;
            let handler = webview2_com::WebMessageReceivedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut from = PWSTR::null();
                args.Source(&mut from)?;
                // (taken at once: a message that is not text ends below with an error)
                if !is_page(&webview2_com::take_pwstr(from), &page2) {
                    return Ok(());
                }
                let mut text = PWSTR::null();
                args.TryGetWebMessageAsString(&mut text)?;
                let text = webview2_com::take_pwstr(text);
                let Some((page, message)) = page_message(&text) else { return Ok(()) };
                if message == "ready" {
                    ready_page.fetch_max(page, std::sync::atomic::Ordering::Relaxed);
                } else {
                    let _ = keys.send((page, message.to_owned()));
                }
                if let Some(c) = &wake {
                    c.request_repaint();
                }
                Ok(())
            }));
            let mut token = 0i64;
            if let Err(e) = built.webview().add_WebMessageReceived(&handler, &mut token) {
                crate::diag::log(format!("email view: keys from the page not available ({e})"));
            }
        }
        Ok((built, context))
    }

    fn discard_view(&mut self) {
        self.failed = true;
        self.view = None;
        self.shown = None;
        self.visible = false;
        self.nav_at = None;
        self.last_rect = None;
        if let Some(ctx) = &self.wake { ctx.request_repaint(); }
    }

    pub fn sync(&mut self, frame: &eframe::Frame, want: Option<(&Message, egui::Rect)>) {
        let Some((m, rect)) = want else {
            // not wanted on the screen: moved away, not hidden
            if self.visible {
                if let Some(v) = &self.view {
                    if v.set_bounds(bounds(away())).is_err() { self.discard_view(); return; }
                }
                self.last_rect = None;
                self.visible = false;
            }
            return;
        };
        if self.view.is_none() && !self.failed {
            // making the view stops the app for ~0.4 s; the window is drawn first, so it never
            // shows an undrawn (black) part meanwhile
            let wait = std::time::Duration::from_millis(60);
            let since = *self.wanted_at.get_or_insert_with(std::time::Instant::now);
            if since.elapsed() < wait {
                if let Some(c) = &self.wake {
                    c.request_repaint_after(wait.saturating_sub(since.elapsed()));
                }
                return;
            }
            self.wanted_at = None;
            self.build(frame, rect);
        }
        let Some(view) = &self.view else { return };
        if self.shown != Some(m.id) {
            // Move the previous document away before any attempt to load its replacement.
            if self.visible {
                if view.set_bounds(bounds(away())).is_err() { self.discard_view(); return; }
                self.last_rect = Some(away());
                self.visible = false;
            }
            self.page += 1;
            self.nav_at = None;
            self.shown = Some(m.id);
            let t = std::time::Instant::now();
            match prepare(m, self.page) {
                Some(html) => {
                    let kb = html.len() / 1024;
                    // (a test copy writes into its own folder, never into the real app's page)
                    let path = page_path();
                    match std::fs::write(&path, html) {
                        Ok(()) => {
                            let r = view.load_url(&file_url(&path));
                            if r.is_ok() {
                                self.nav_at = Some(std::time::Instant::now());
                            }
                            crate::diag::log(format!("email view: page asked ({kb} KB, made in {} ms){}", t.elapsed().as_millis(), r.err().map(|e| format!(" — {e}")).unwrap_or_default()));
                        }
                        Err(e) => crate::diag::log(format!("email view: the page could not be written: {e}")),
                    }
                }
                None => crate::diag::log(format!("email view: no page for the message ({})", if m.html_path.is_empty() { "no formatted text" } else { "its file can't be read" })),
            }
            if self.nav_at.is_none() {
                if let Some(ctx) = &self.wake { ctx.request_repaint(); }
            }
        }
        let ready = self.document_ready();
        if !ready {
            if let (Some(c), Some(t)) = (&self.wake, self.nav_at) {
                let remaining = DOCUMENT_TIMEOUT.saturating_sub(t.elapsed());
                if !remaining.is_zero() { c.request_repaint_after(remaining); }
            }
        }
        let target = if ready { rect } else { away() };
        if self.last_rect != Some(target) {
            if view.set_bounds(bounds(target)).is_err() {
                self.discard_view();
                return;
            }
            self.last_rect = Some(target);
        }
        if ready && self.reported_page != Some(self.page) {
            self.reported_page = Some(self.page);
            if let Some(t) = self.nav_at {
                crate::diag::log(format!("email view: page loaded after {} ms", t.elapsed().as_millis()));
            }
        }
        self.visible = ready;
    }

    /// Runs a piece of the page's script (tests).
    pub fn run_js(&self, js: &str) {
        if let Some(v) = &self.view {
            let _ = v.evaluate_script(js);
        }
    }

    /// Takes a picture of the email shown (in the background; it lands in `shot`). At most
    /// about once a second.
    pub fn capture(&mut self) {
        use std::sync::atomic::Ordering;
        if !self.visible || self.shot_busy.load(Ordering::Relaxed) || self.shot_at.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(900)) {
            return;
        }
        let (Some(v), Some(id)) = (&self.view, self.shown) else { return };
        self.shot_at = Some(std::time::Instant::now());
        #[cfg(windows)]
        unsafe {
            use wry::WebViewExtWindows;
            use windows::Win32::System::Com::STREAM_SEEK_SET;
            let Some(stream) = windows::Win32::UI::Shell::SHCreateMemStream(None) else { return };
            let (out, busy, wake, keep) = (self.shot.clone(), self.shot_busy.clone(), self.wake.clone(), stream.clone());
            busy.store(true, Ordering::Relaxed);
            let handler = webview2_com::CapturePreviewCompletedHandler::create(Box::new(move |res| {
                busy.store(false, Ordering::Relaxed);
                if res.is_ok() {
                    let _ = keep.Seek(0, STREAM_SEEK_SET, None);
                    let mut bytes = Vec::new();
                    let mut chunk = vec![0u8; 256 * 1024];
                    loop {
                        let mut read = 0u32;
                        let _ = keep.Read(chunk.as_mut_ptr() as *mut _, chunk.len() as u32, Some(&mut read));
                        if read == 0 {
                            break;
                        }
                        bytes.extend_from_slice(&chunk[..read as usize]);
                    }
                    if let Ok(mut g) = out.lock() {
                        *g = Some((id, bytes));
                    }
                    if let Some(c) = &wake {
                        c.request_repaint();
                    }
                }
                Ok(())
            }));
            if v.webview().CapturePreview(webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG, &stream, &handler).is_err() {
                self.shot_busy.store(false, Ordering::Relaxed);
            }
        }
    }

    /// The email shown now (its id), when it is shown.
    pub fn shown(&self) -> Option<u64> {
        self.shown.filter(|_| self.visible)
    }

    pub fn bench_content_ready(&self, id: u64) -> bool {
        self.shown() == Some(id) && self.document_ready()
    }

    fn document_ready(&self) -> bool {
        self.nav_at.is_some() && self.ready_page.load(std::sync::atomic::Ordering::Relaxed) == self.page
    }

    pub fn content_failed(&self, id: u64) -> bool {
        self.failed || (self.shown == Some(id) && !self.document_ready()
            && self.nav_at.is_none_or(|t| t.elapsed() >= DOCUMENT_TIMEOUT))
    }

    /// Keys pressed inside the email since last time.
    pub fn keys(&self) -> Vec<String> {
        self.keys.1.try_iter().filter_map(|(page, key)| {
            (self.shown.is_some() && page == self.page && mail_view_message_visible(&key, self.visible,
                || std::env::var("POCZTA_START").as_deref() == Ok("htmlfirst"))).then_some(key)
        }).collect()
    }

    /// Forget what is shown, e.g. after the message got its formatted version.
    pub fn reload(&mut self) {
        self.shown = None;
    }

    /// Forget this message if it is the one shown (or kept while hidden): it changed.
    pub fn forget(&mut self, id: u64) {
        if self.shown == Some(id) {
            self.shown = None;
        }
    }

    /// After switching the theme: the page background and the email shown again.
    pub fn retheme(&mut self) {
        self.shown = None;
        if let Some(v) = &self.view {
            let _ = v.set_background_color(if crate::theme::is_dark() { (0x1E, 0x1F, 0x22, 255) } else { (255, 255, 255, 255) });
            use wry::WebViewExtWindows;
            let _ = v.set_theme(theme());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn late_page_completion_and_keys_do_not_apply_to_the_new_document() {
        use std::sync::atomic::Ordering;
        let mut view = MailView { shown: Some(2), page: 2, nav_at: Some(std::time::Instant::now()), ..Default::default() };
        let (old, _) = page_message("1:ready").unwrap();
        view.ready_page.fetch_max(old, Ordering::Relaxed);
        assert!(!view.bench_content_ready(2));
        view.ready_page.fetch_max(2, Ordering::Relaxed);
        view.ready_page.fetch_max(old, Ordering::Relaxed);
        view.visible = true;
        assert!(view.bench_content_ready(2));
        view.keys.0.send((old, "delete".into())).unwrap();
        let (page, message) = page_message("2:marked-2").unwrap();
        view.keys.0.send((page, message.into())).unwrap();
        view.keys.0.send((2, "elsewhere:2:example.com".into())).unwrap();
        assert_eq!(view.keys(), ["marked-2", "elsewhere:2:example.com"]);
        view.nav_at = None;
        assert!(view.content_failed(2));
        assert!(!view.bench_content_ready(2));
    }

    #[test]
    fn htmlfirst_observes_script_probes_before_showing_the_current_document() {
        for marker in ["email-script", "email-attribute"] {
            assert!(mail_view_message_visible(marker, false, || true));
            assert!(!mail_view_message_visible(marker, false, || false));
        }
        assert!(!mail_view_message_visible("delete", false, || true));
        assert!(mail_view_message_visible("delete", true, || false));
    }

    #[test]
    fn offline_email_policy_allows_only_embedded_resources() {
        let mut html = "<img src=\"https://example.invalid/track.gif\">".to_string();
        only_own_script(&mut html, "test", "", true);
        let (policy, _) = html.split_once("<img").unwrap();
        assert!(policy.contains("default-src 'none'; img-src data:; style-src 'unsafe-inline'; form-action 'none'"));
        assert!(!policy.contains("file:"));
    }

    #[test]
    fn email_scripts_are_refused_before_anything_of_the_email() {
        let rule_at = |page: &str| {
            let mut h = page.to_string();
            only_own_script(&mut h, "n1", "<style></style>", false);
            h.find("<meta charset").unwrap()
        };
        // the email's doctype copied ahead of the rule and the app's head, then the email as it was
        let mut h = "\u{feff}<!-- note -->\r\n<!DOCTYPE html><html><script>x()</script>".to_string();
        only_own_script(&mut h, "n1", "<style></style>", false);
        assert!(h.starts_with("<!DOCTYPE html><meta charset=\"utf-8\"><meta http-equiv=\"Content-Security-Policy\""));
        assert!(h.contains("script-src 'nonce-n1'") && h.ends_with("\"><style></style><!-- note -->\r\n<!DOCTYPE html><html><script>x()</script>"));
        // anything else: the rule is the very first thing, before all of the email
        for page in [
            "<script>x()</script><!doctype html><html><p>a",
            "<html><p onclick=\"x()\">a",
            "x<!doctype html><html><head><script>x()</script>",
            "<!-- <!doctype html> --><html><body><script>x()</script>",
            "<!-- not closed <!doctype html><html><script>x()</script>",
            // a comment ended the other way the browser knows: still before its script
            "<!--x--!><script>x()</script><!--y--><html><head></head>",
            // a doctype with anything but plain letters (a switch of the text's encoding) is not copied
            "<!doctype html \u{1b}$B><html><script>x()</script>",
        ] {
            assert_eq!(rule_at(page), 0, "{page}");
        }
        // (a doctype the scan takes from a comment ended so only moves to the front: the rule still leads the email)
        assert_eq!(rule_at("<!--x--!><script>x()</script><!--y--><!doctype html>"), "<!doctype html>".len());
        // a bare piece of HTML is laid out as a modern page
        assert_eq!(rule_at("<p>a"), "<!doctype html>".len());
        // a doctype over two lines, after an XML prolog, is still the email's own
        let xhtml = "<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\"\r\n \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">";
        assert_eq!(rule_at(&format!("<?xml version=\"1.0\"?>\r\n{xhtml}<html>")), xhtml.len());
        // stylesheets loaded late no longer need a script attribute of their own
        let late = no_waiting_for_internet("<link rel=\"stylesheet\" href=\"https://a.example/s.css\"><style>@import url(https://a.example/t.css);</style>");
        assert!(!late.contains("onload") && late.matches("data-pz-late").count() == 2);
    }

    #[test]
    fn an_email_cannot_send_the_view_to_other_files_nor_start_them() {
        let page = std::path::Path::new(r"C:\Users\Józef K\AppData\Local\Poczta\cache\view.html");
        // its own page, however the browser writes the address
        assert!(is_page("file:///C:/Users/J%C3%B3zef%20K/AppData/Local/Poczta/cache/view.html#top", page));
        assert!(is_page("file:///c:/users/józef k/appdata/local/poczta/cache/VIEW.html", page));
        assert!(is_page("file://srv/share/d/view.html", std::path::Path::new(r"\\srv\share\d\view.html")));
        // the same name elsewhere (an attachment saved under it), another file, another computer
        assert!(!is_page("file:///C:/Users/J%C3%B3zef%20K/AppData/Local/Poczta/attachments/view.html", page));
        assert!(!is_page("file:///C:/Users/J%C3%B3zef%20K/AppData/Local/Poczta/cache/0123456789abcdef.html", page));
        assert!(!is_page("file://evil/share/Users/Józef K/AppData/Local/Poczta/cache/view.html", page) && !is_page("about:blank", page));
        // only web and mail addresses go out by themselves, a phone number only when clicked
        assert!(web("https://a.example/", false) && web("MAILTO:a@b.pl", false) && web("tel:+48123", true) && !web("tel:+48123", false));
        assert!(!web("file:///C:/Windows/System32/calc.exe", true) && !web("ms-msdt:/id x", true) && !web("search-ms:query=x", true));
    }

    #[test]
    fn an_email_with_its_own_dark_look_is_told_apart() {
        assert!(has_own_dark("<style>@media (prefers-color-scheme: dark){body{background:#000}}</style>"));
        assert!(has_own_dark("<STYLE>@media (Prefers-Color-Scheme:DARK){a{color:#fff}}</STYLE>"));
        assert!(!has_own_dark("<style>@media (prefers-color-scheme: light){body{background:#fff}}</style>"));
        assert!(!has_own_dark("<p>a dark day; prefers-color-scheme"));
    }
}
