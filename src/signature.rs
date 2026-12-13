//! Gmail settings for Google sign-in, recent sent messages for password accounts.
use crate::model::{Account, Folder, Message};
use scraper::{ElementRef, Html, Selector};
use std::io::Read;

#[derive(Clone, Debug, Default)]
pub struct Found {
    pub html: String,
    pub text: String,
    /// pictures inside the signature: (content id, cached file)
    pub images: Vec<(String, String)>,
}

type PhotoChoice = Result<Option<(String, String)>, ()>;
pub type Sources = Vec<([u8; 32], Option<String>)>;
pub struct Refresh {
    pub account: String,
    pub google: bool,
    pub manual: bool,
    pub result: Option<Found>,
    pub complete: bool,
    pub source: Option<Sources>,
}

impl Refresh {
    pub fn matches(&self, a: &Account) -> bool {
        self.account == crate::net::account_id(a) && self.google == a.use_oauth && (!self.google || crate::google::ready(a))
    }

    pub fn notice(&self) -> Option<&'static str> {
        match (&self.result, self.complete) {
            (None, _) if self.google => Some("failed"),
            (None, _) if self.manual => Some("missing"),
            (Some(_), false) => Some("image"),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Editor {
    pub email: String,
    pub text: String,
    pub html: String,
    pub images: Vec<(String, String)>,
    pub picking: Option<std::sync::mpsc::Receiver<PhotoChoice>>,
    pub saving: Option<(std::time::Instant, std::sync::mpsc::Receiver<Option<Found>>)>,
    pub save_failed: bool,
    pub failed: bool,
}

impl Editor {
    pub fn new(a: &Account) -> Self {
        let mut draft = Self {
            email: a.email.clone(),
            ..Default::default()
        };
        if present(a) {
            draft.text = a.signature_text.clone();
            draft.html = if a.signature_html.is_empty() { text_to_html(&draft.text) } else { a.signature_html.clone() };
            draft.images = a.signature_images.clone();
        }
        draft
    }
}

pub fn bind(a: &mut Account) {
    if a.signature_owner.is_empty() && present(a) {
        a.signature_owner = a.email.trim().to_owned();
    }
}

pub fn present(a: &Account) -> bool {
    (a.signature_owner.is_empty() || a.signature_owner.eq_ignore_ascii_case(a.email.trim()))
        && (!a.signature_text.trim().is_empty() || !a.signature_html.trim().is_empty())
}

/// Legacy automatic signatures may be guesses from private text. Keep them
/// visible in settings, but require a new import or an explicit local save.
pub fn usable(a: &Account) -> bool {
    present(a) && (!a.signature_auto || a.signature_source.is_some())
}

pub fn for_editor(a: &Account) -> Option<String> {
    (a.signature_on && usable(a)).then(|| {
        let html = if a.signature_html.trim().is_empty() {
            text_to_html(&a.signature_text)
        } else {
            a.signature_html.clone()
        };
        crate::compose_view::show_cids(&html, &a.signature_images)
    })
}

impl Found {
    /// Keep the browser's layout. Only pictures already in this editor, pasted
    /// image bytes and downloadable HTTPS images may become MIME parts.
    pub fn edited(html: String, images: &[(String, String)], online: bool) -> Option<Self> {
        use base64::Engine;
        let mut f = Self::gmail(html);
        let ok = f.embed_with(|url| {
            if let Some(image) = images.iter().find(|(_, path)| crate::webview::is_page(url, std::path::Path::new(path))) {
                return std::path::Path::new(&image.1).is_file().then(|| image.clone());
            }
            if url.get(..11).is_some_and(|s| s.eq_ignore_ascii_case("data:image/")) {
                let (header, data) = url.split_once(',')?;
                if !header.to_ascii_lowercase().ends_with(";base64") { return None }
                let data: String = data.split_ascii_whitespace().collect();
                if data.len() > 2_666_668 { return None }
                let bytes = base64::engine::general_purpose::STANDARD.decode(data).ok()?;
                return (bytes.len() <= 2_000_000).then(|| picture(&bytes)).flatten();
            }
            if online { download(url, true) } else { None }
        });
        (ok && (!f.text.trim().is_empty() || !f.images.is_empty())).then_some(f)
    }

    pub fn apply(self, a: &mut Account) {
        a.signature_owner = a.email.trim().to_owned();
        a.signature_source = None;
        a.signature_html = self.html;
        a.signature_text = self.text;
        a.signature_images = self.images;
    }

    pub fn local(text: String, images: Vec<(String, String)>) -> Self {
        let mut html = text_to_html(&text);
        for (cid, _) in &images {
            let cid = cid.replace('&', "&amp;").replace('"', "&quot;").replace('<', "&lt;");
            if !html.is_empty() {
                html.push_str("<br>");
            }
            html.push_str(&format!(r#"<img src="cid:{cid}" width="96" alt="">"#));
        }
        Self { html, text, images }
    }

    /// Cache each URL independently of surrounding text. Retry failures on request.
    pub fn refresh(mut self, a: &Account, manual: bool, mut fetch: impl FnMut(&str) -> Option<(String, String)>) -> (Self, Sources, bool) {
        use sha2::{Digest, Sha256};
        let previous = a.signature_source.as_deref().filter(|_| present(a)).unwrap_or_default();
        let retry_missing = previous.iter().any(|(_, id)| id.is_none());
        let mut sources = Vec::new();
        let mut failed = false;
        self.images.retain(|(_, path)| std::path::Path::new(path).is_file());
        let complete = self.embed_with(|url| {
            let key: [u8; 32] = Sha256::digest(url.as_bytes()).into();
            let known = previous.iter().find(|(hash, _)| hash == &key);
            let cached = known
                .and_then(|(_, id)| id.as_ref())
                .and_then(|id| a.signature_images.iter().find(|(cid, _)| cid == id))
                .filter(|(_, file)| std::path::Path::new(file).is_file())
                .cloned();
            let image = if (!manual && known.is_some_and(|(_, id)| id.is_none())) || ((!manual || retry_missing) && cached.is_some()) {
                cached
            } else {
                let result = fetch(url);
                failed |= result.is_none();
                result.or(cached)
            };
            sources.push((key, image.as_ref().map(|(cid, _)| cid.clone())));
            image
        });
        (self, sources, complete && !failed)
    }

    pub fn gmail(html: String) -> Self {
        let doc = Html::parse_fragment(&html);
        Self {
            text: text_of(&doc.root_element()),
            html,
            images: vec![],
        }
    }

    fn embed_with(&mut self, mut fetch: impl FnMut(&str) -> Option<(String, String)>) -> bool {
        let mut doc = Html::parse_fragment(&self.html);
        let mut complete = true;
        let mut changed = false;
        let mut urls = std::collections::HashMap::new();
        for node in doc.tree.values_mut() {
            let scraper::Node::Element(el) = node else { continue };
            if el.name() != "img" {
                continue;
            }
            if el.attr("src").is_none_or(|s| s.trim().is_empty()) {
                complete = false;
            }
            let before = el.attrs.len();
            el.attrs.retain(|(name, _)| &*name.local != "srcset");
            changed |= before != el.attrs.len();
            for (name, value) in &mut el.attrs {
                if &*name.local != "src" {
                    continue;
                }
                if value.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("cid:")) {
                    if let Some((cid, path)) = self.images.iter().find(|(cid, _)| cid.eq_ignore_ascii_case(&value[4..])) {
                        complete &= std::path::Path::new(path).is_file();
                        *value = format!("cid:{cid}").into();
                        changed = true;
                    } else {
                        complete = false;
                    }
                    continue;
                }
                let src = value.to_string();
                let next = urls.len();
                let cid = urls.entry(src.clone()).or_insert_with(|| {
                    if next >= 8 || self.images.len() >= 8 {
                        return None;
                    }
                    let (cid, path) = fetch(&src)?;
                    if !self.images.iter().any(|(id, _)| id == &cid) {
                        self.images.push((cid.clone(), path));
                    }
                    Some(cid)
                });
                if let Some(cid) = cid {
                    *value = format!("cid:{cid}").into();
                    changed = true;
                } else {
                    complete = false;
                }
            }
        }
        if changed {
            self.html = doc.root_element().inner_html();
        }
        complete
    }
}

pub fn picture(bytes: &[u8]) -> Option<(String, String)> {
    let ext = match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => "png",
        image::ImageFormat::Jpeg => "jpg",
        image::ImageFormat::Gif => "gif",
        image::ImageFormat::WebP => "webp",
        _ => return None,
    };
    let (_, path, _) = crate::rich::store_picture(bytes, ext)?;
    let file = std::path::Path::new(&path);
    if !file.is_file() {
        return None;
    }
    Some((format!("sig-{}@poczta", file.file_stem()?.to_str()?), path))
}

pub fn download(src: &str, from_settings: bool) -> Option<(String, String)> {
    use std::net::{IpAddr, ToSocketAddrs};
    let url = url::Url::parse(src).ok()?;
    let host = url.domain()?;
    if url.scheme() != "https" || url.port().is_some() || (!from_settings && !host.ends_with(".googleusercontent.com")) {
        return None;
    }
    let agent = ureq::AgentBuilder::new()
        .tls_connector(std::sync::Arc::new(native_tls::TlsConnector::new().ok()?))
        .redirects(0)
        .resolver(|addr: &str| {
            Ok(addr
                .to_socket_addrs()?
                .filter(|addr| match addr.ip().to_canonical() {
                    IpAddr::V4(ip) => {
                        !ip.is_private()
                            && !ip.is_loopback()
                            && !ip.is_link_local()
                            && !ip.is_multicast()
                            && ip.octets()[0] != 0
                            && !matches!(ip.octets(), [100, 64..=127, _, _])
                    }
                    IpAddr::V6(ip) => ip.segments()[0] & 0xe000 == 0x2000,
                })
                .collect())
        })
        .timeout(std::time::Duration::from_secs(8))
        .build();
    let mut data = Vec::new();
    agent.get(url.as_str()).call().ok()?.into_reader().take(2_000_001).read_to_end(&mut data).ok()?;
    if data.len() > 2_000_000 {
        return None;
    }
    picture(&data)
}

/// How many recent sent messages are looked at.
const RECENT: usize = 30;

/// Inside a quoted earlier message (someone else's signature lives there).
fn quoted(el: &ElementRef) -> bool {
    el.ancestors().filter_map(ElementRef::wrap).any(quote_container)
}

fn quote_container(a: ElementRef<'_>) -> bool {
    let v = a.value();
    v.name() == "blockquote"
        || v.attr("class").is_some_and(|c| c.contains("gmail_quote") || c.contains("quote"))
        || v.attr("id").is_some_and(|i| {
            let i = i.to_lowercase();
            i.contains("reply") || i.contains("quote") || i.contains("divrplyfwdmsg") || i.contains("appendonsend")
        })
}

fn text_of(el: &ElementRef) -> String {
    text_before(el, None)
}

fn text_before(el: &ElementRef, stop: Option<ElementRef<'_>>) -> String {
    use ego_tree::iter::Edge;
    let mut text = String::new();
    for edge in el.traverse() {
        let node = match edge {
            Edge::Open(n) => {
                if stop.is_some_and(|s| n.id() == s.id()) {
                    break;
                }
                if let Some(t) = n.value().as_text() {
                    if stop.is_none() || !n.ancestors().filter_map(ElementRef::wrap).any(quote_container) {
                        text.push_str(t);
                    }
                }
                n
            }
            Edge::Close(n) => n,
        };
        if let Some(e) = node.value().as_element() {
            match e.name() {
                "br" | "div" | "p" | "li" | "tr" | "table" => text.push('\n'),
                "td" | "th" => text.push(' '),
                _ => {}
            }
        }
    }
    text.lines()
        .map(|s| s.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("\n")
}

fn images_of(html: &str, m: &Message) -> Vec<(String, String)> {
    let doc = Html::parse_fragment(html);
    let mut images = Vec::new();
    for img in doc.select(&Selector::parse("img[src]").unwrap()) {
        let src = img.attr("src").unwrap_or_default();
        if !src.get(..4).is_some_and(|s| s.eq_ignore_ascii_case("cid:")) {
            continue;
        }
        if let Some(image) = m.inline.iter().find(|(id, _)| id.eq_ignore_ascii_case(&src[4..])) {
            if !images.contains(image) {
                images.push(image.clone());
            }
        }
    }
    images
}

/// A line that starts the quoted earlier message ("> …", "-----Original Message-----",
/// "On … wrote:", "W dniu … napisał:").
pub(crate) fn quote_start(line: &str) -> bool {
    let t = line.trim();
    let lower = t.to_lowercase();
    t.starts_with('>')
        || t.starts_with("------")
        || lower.starts_with("-----original")
        || lower.starts_with("from: ")
        || lower.starts_with("od: ")
        || lower.starts_with("wysłane z ")
        || (lower.starts_with("w dniu ") && lower.ends_with(':'))
        || (lower.starts_with("dnia ") && lower.ends_with(':'))
        || (lower.starts_with("on ") && lower.ends_with("wrote:"))
}

/// Only import explicit signature markup. Repeated text can be private correspondence.
pub fn detect(msgs: &[Message]) -> Option<Found> {
    let mut sent: Vec<&Message> = msgs.iter().filter(|m| m.folder == Folder::Sent && !m.sample).collect();
    sent.sort_by(|a, b| b.date.cmp(&a.date));
    sent.truncate(RECENT);
    if sent.is_empty() {
        return None;
    }

    let marked = Selector::parse(
        ".gmail_signature, [data-smartmail=gmail_signature], #signature, .signature, #Signature, [id^=signature_], .moz-signature, #x_signature",
    )
    .ok()?;
    let own_signature = Selector::parse(".pz-message, .pz-sig").ok()?;
    let boundary = Selector::parse("#divRplyFwdMsg, #x_divRplyFwdMsg, #appendonsend").ok()?;
    let quoted_body = Selector::parse("blockquote, .gmail_quote, .pz-quote").ok()?;
    for m in &sent {
        if m.html_path.is_empty() {
            continue;
        }
        let Ok(html) = std::fs::read_to_string(&m.html_path) else { continue };
        let doc = Html::parse_document(&html);
        // Never learn from Poczta's own editable signature, including a resent draft.
        if doc.select(&own_signature).any(|e| !quoted(&e)) {
            continue;
        }
        let Some(el) = doc.select(&marked).find(|e| !quoted(e)) else { continue };
        let boundary_before = doc
            .root_element()
            .descendants()
            .take_while(|n| n.id() != el.id())
            .filter_map(ElementRef::wrap)
            .any(|e| boundary.matches(&e) && !quoted(&e));
        if boundary_before
            || el.select(&quoted_body).next().is_some()
            || text_before(&doc.root_element(), Some(el)).lines().any(|line| {
                quote_start(line)
                    || line
                        .split_once(':')
                        .is_some_and(|(key, _)| matches!(key.trim().to_ascii_lowercase().as_str(), "from" | "od"))
            })
        {
            continue;
        }
        let text = text_of(&el);
        if (text.is_empty() && !el.html().contains("<img")) || text.len() > 2000 {
            continue;
        }
        let html = el.html();
        let images = images_of(&html, m);
        return Some(Found { html, text, images });
    }

    None
}

/// Plain text as simple HTML (line breaks kept).
pub fn text_to_html(t: &str) -> String {
    let esc = t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
    esc.lines().collect::<Vec<_>>().join("<br>\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signature_newest_marked_beats_old_majority_and_quotes() {
        let sent = |html: &str, days| {
            let mut m = Message::blank();
            m.folder = Folder::Sent;
            m.date -= chrono::Duration::days(days);
            m.html_path = crate::model::cache_put(html.as_bytes(), "html");
            m
        };
        let old = sent(r#"<div class="gmail_signature">Old signature</div>"#, 1);
        let new = sent(
            r#"<div class="gmail_quote">On Monday, Alice wrote:<blockquote><div class="pz-sig">Quoted</div></blockquote></div><div class="gmail_signature">New signature</div>"#,
            0,
        );
        assert_eq!(detect(&[old.clone(), new, old]).unwrap().text, "New signature");
    }

    #[test]
    fn signature_does_not_learn_from_drafts_or_forwarded_siblings() {
        for html in [
            r#"<div>From:&nbsp;Alice</div><div class="gmail_signature">Alice</div>"#,
            r#"<div><b>From</b>: Alice</div><div class="gmail_signature">Alice</div>"#,
            r#"<hr><div><b>From:</b> Alice</div><div class="gmail_signature">Alice</div>"#,
            r#"<div class="pz-message"><div class="gmail_signature">Resent</div></div>"#,
            r#"<div class="pz-sig"><div class="gmail_signature">Other sender</div></div>"#,
            r#"<div id="divRplyFwdMsg">From: A</div><div id="Signature">Other sender</div>"#,
            r#"<div>---------- Forwarded message ---------</div><div class="gmail_signature">Other sender</div>"#,
        ] {
            let mut m = Message::blank();
            m.folder = Folder::Sent;
            m.html_path = crate::model::cache_put(html.as_bytes(), "html");
            m.body = "Hi\nOther\nsender".into();
            assert!(detect(&[m.clone(), m]).is_none());
        }
    }

    #[test]
    fn signature_never_reuses_duplicate_messages() {
        let mut m = Message::blank();
        m.folder = Folder::Sent;
        m.body = "Private\nReport\nDetails".into();
        let mut reply = m.clone();
        reply.html_path = crate::model::cache_put(b"<blockquote>old</blockquote>", "html");
        assert!(detect(&[m.clone(), m, reply.clone(), reply.clone(), reply]).is_none());
    }

    #[test]
    fn signature_never_guesses_from_unmarked_private_html() {
        let sent: Vec<_> = (0..3)
            .map(|i| {
                let mut m = Message::blank();
                m.folder = Folder::Sent;
                m.body = format!("Private {i}\nRegards\nJan");
                m.html_path = crate::model::cache_put(format!("<div>Private {i}<br>Regards<br>Jan</div>").as_bytes(), "html");
                m
            })
            .collect();
        assert!(detect(&sent).is_none());
    }

    #[test]
    fn signature_owner_and_refresh_source_must_match() {
        let mut a = Account::default();
        Found::local("A".into(), vec![]).apply(&mut a);
        let mut reply = Refresh {
            account: crate::net::account_id(&a),
            google: false,
            manual: false,
            result: None,
            complete: true,
            source: None,
        };
        assert!(reply.matches(&a));
        assert_eq!(reply.notice(), None);
        reply.manual = true;
        assert_eq!(reply.notice(), Some("missing"));
        reply.google = true;
        assert!(!reply.matches(&a));
        assert_eq!(reply.notice(), Some("failed"));
        reply.google = false;
        a.email = "other@example.org".into();
        assert!(!reply.matches(&a));
        assert!(!present(&a));
        assert!(for_editor(&a).is_none());
    }

    #[test]
    fn signature_cache_preserves_images_and_does_not_retry_partial_imports() {
        let mut a = Account::default();
        let html = r#"<img src="a"><img src="b">"#;
        for partial in [true, false] {
            let (f, source, complete) = Found::gmail(html.into()).refresh(&a, true, |src| {
                if partial && src == "b" {
                    return None;
                }
                picture(include_bytes!("../assets/poczta.png"))
            });
            assert_ne!(complete, partial);
            f.apply(&mut a);
            a.signature_source = Some(source.clone());
            let (edited, _, _) = Found::gmail(format!("Updated{html}")).refresh(&a, false, |_| panic!("unexpected fetch after text edit"));
            assert_eq!(edited.text, "Updated");
            assert_eq!(edited.images, a.signature_images);
            let (cached, _, ok) = Found::gmail(html.into()).refresh(&a, false, |_| panic!("unexpected fetch"));
            assert_eq!(ok, complete);
            assert_eq!(cached.images, a.signature_images);
            let (retry, saved, ok) = Found::gmail(html.into()).refresh(&a, true, |_| None);
            assert!(!ok);
            assert_eq!(saved, source);
            assert_eq!(retry.images, a.signature_images);
            if partial {
                let (merged, _, ok) = Found::gmail(html.into()).refresh(&a, true, |url| {
                    assert_eq!(url, "b");
                    Some(("second".into(), a.signature_images[0].1.clone()))
                });
                assert!(ok);
                assert_eq!(merged.images.len(), 2);
            }
        }
        let (changed, _, _) = Found::gmail("B".into()).refresh(&a, false, |_| None);
        assert_eq!(changed.text, "B");
        a.signature_images[0].1.clear();
        let (broken, _, complete) = Found::gmail(html.into()).refresh(&a, false, |_| None);
        assert!(!complete && broken.images.is_empty());
    }

    #[test]
    fn signature_handles_inline_text_repeated_images_and_missing_files() {
        let mut missing = Found::gmail(r#"<img src="cid:gone">"#.into());
        missing.images.push(("gone".into(), String::new()));
        let (missing, _, ok) = missing.refresh(&Account::default(), false, |_| None);
        assert!(!ok && missing.images.is_empty());
        let mut f = Found::gmail(r#"<div><b>Jan</b> Kowalski<br>IT</div><img src="a"><img src="b">"#.into());
        assert_eq!(f.text, "Jan Kowalski\nIT");
        assert!(f.embed_with(|_| Some(("logo2".into(), "x".into()))));
        assert_eq!(f.images.len(), 1);
        let mut m = Message::blank();
        m.inline = vec![("logo".into(), "y".into()), ("logo2".into(), "x".into())];
        assert_eq!(images_of(&f.html, &m), f.images);
        assert!(!Found::gmail(r#"<img src="cid:gone">"#.into()).embed_with(|_| None));
        assert!(!Found::gmail(r#"<img srcset="a 2x">"#.into()).embed_with(|_| None));
        let (html, images) = crate::compose_view::to_email(r#"<img src="file:///C:/missing-private-path.png">"#);
        assert!(!html.contains("missing-private-path"));
        assert!(images.is_empty());
    }

    #[test]
    fn signature_cids_are_exact_and_do_not_rewrite_text() {
        let html = r#"<p>"cid:logo"</p><a href="cid:logo">link</a><img src=cid:logo2>cid:logo"#;
        let h = crate::compose_view::show_cids(html, &[("logo".into(), "wrong.png".into()), ("logo2".into(), "right.png".into())]);
        assert!(h.contains("right.png"));
        assert!(!h.contains("wrong.png"));
        assert!(h.ends_with("cid:logo"));
        assert!(h.contains(r#"<p>"cid:logo"</p>"#));
        assert!(h.contains(r#"href="cid:logo""#));
    }

    #[test]
    fn signature_settings_clear_and_local_text_is_escaped() {
        let mut a = Account::default();
        Found::local("A & B\n<test>".into(), vec![]).apply(&mut a);
        assert!(present(&a) && for_editor(&a).is_none());
        a.signature_auto = false;
        assert_eq!(for_editor(&a).unwrap(), "A &amp; B<br>\n&lt;test&gt;");
        Found::gmail(String::new()).apply(&mut a);
        assert!(for_editor(&a).is_none());
    }

    #[test]
    fn signature_embeds_only_images_and_preserves_links() {
        let mut f =
            Found::gmail(r#"<a href="https://example.org/a">Anna</a><img width="80" src="https://example.org/a"><img src="https://example.org/a">"#.into());
        assert!(f.embed_with(|_| Some(("photo".into(), "photo.png".into()))));
        assert_eq!(f.images.len(), 1);
        assert_eq!(f.html.matches("cid:photo").count(), 2);
        assert!(f.html.contains(r#"href="https://example.org/a""#));
        assert!(f.html.contains(r#"width="80""#));
        assert_eq!(f.text, "Anna");
    }

    #[test]
    fn signature_photo_only_and_unavailable_source() {
        let mut f = Found::gmail(r#"<img src="https://example.org/a">"#.into());
        assert!(!f.embed_with(|_| None));
        let mut a = Account::default();
        f.apply(&mut a);
        assert!(present(&a));
        a.signature_on = false;
        assert!(for_editor(&a).is_none());
    }

    #[test]
    fn signature_html_editor_preserves_layout_and_embeds_only_used_photos() {
        let photo = picture(include_bytes!("../assets/poczta.png")).unwrap();
        let mut a = Account::default();
        let html = format!(
            r#"<table><tr><td><img style="border-radius:50%" src="cid:{}"></td><td style="border-left:2px solid blue"><a href="mailto:test@example.org"><b>Ada</b></a></td></tr></table>"#,
            photo.0
        );
        Found { html, text: "Ada".into(), images: vec![photo.clone(), ("unused".into(), "unused.png".into())] }.apply(&mut a);
        let e = Editor::new(&a);
        assert_eq!(e.images.len(), 2);
        let shown = crate::compose_view::show_cids(&e.html, &e.images);
        let saved = Found::edited(shown.replace("Ada", "Anna"), &e.images, false).unwrap();
        assert!(saved.html.contains("border-radius:50%") && saved.html.contains("border-left:2px solid blue"));
        assert!(saved.html.contains("mailto:test@example.org") && saved.html.contains("<b>Anna</b>"));
        assert!(!saved.html.contains("file:"));
        assert_eq!(saved.text, "Anna");
        assert_eq!(saved.images, vec![photo]);
        assert!(Found::edited("<img src=\"file:///unknown.png\">".into(), &[], false).is_none());
        assert!(Found::edited("<br>".into(), &[], false).is_none());
    }

    #[test]
    fn signature_html_paste_data_image_and_preview() {
        use base64::Engine;
        let data = base64::engine::general_purpose::STANDARD.encode(include_bytes!("../assets/poczta.png"));
        let html = format!(r#"<b>Anna</b><img src="data:image/png;base64,{data}">"#);
        let f = Found::edited(html.clone(), &[], false).unwrap();
        let wrapped = html.replace("data:image/png;base64,", "DATA:image/PNG;BASE64,\r\n ");
        assert_eq!(Found::edited(wrapped, &[], false).unwrap().images, f.images);
        assert!(f.html.contains("cid:") && !f.html.contains("data:image/"));
        assert_eq!(f.images.len(), 1);
        for edit in [false, true] {
            let page = crate::compose_view::signature_page(&html, edit);
            assert!(page.contains(&format!("editableSignature={edit}")));
            if let Some(dir) = std::env::var_os("POCZTA_SIGNATURE_TEST_DIR") {
                std::fs::write(std::path::Path::new(&dir).join(if edit { "edit.html" } else { "preview.html" }), page).unwrap();
            }
        }
    }

    #[test]
    fn signature_inline_mime_roundtrip() {
        let img = picture(include_bytes!("../assets/poczta.png")).unwrap();
        let mut a = Account {
            email: "sender@example.org".into(),
            display_name: "Test".into(),
            ..Default::default()
        };
        Found::local("Anna".into(), vec![img]).apply(&mut a);
        a.signature_auto = false;
        let (html, inline) = crate::compose_view::to_email(&for_editor(&a).unwrap());
        assert_eq!(inline.len(), 1);
        assert!(html.contains(&format!("cid:{}", inline[0].0)));
        assert!(!html.contains("file:"));
        let cid = inline[0].0.clone();
        let out = crate::net::Outgoing {
            id: 1,
            to: "a@example.org".into(),
            cc: String::new(),
            subject: "Test".into(),
            body: a.signature_text.clone(),
            html: Some(html),
            inline,
            files: vec![],
        };
        let raw = String::from_utf8(crate::net::build_email(&a, &out).unwrap().formatted()).unwrap();
        assert!(raw.contains("multipart/related"));
        assert!(raw.contains(&format!("Content-ID: <{cid}>")));
        assert!(raw.contains("Content-Disposition: inline"));
    }
}
