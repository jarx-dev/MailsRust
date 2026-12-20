use super::*;

/// A picture used inside an email.
#[derive(Clone)]
pub(super) enum ImgState {
    Loading,
    Ready(Arc<[u8]>),
    Failed,
}

/// Ids of messages opened from .eml files (the mailbox's own ids never get this high).
pub(super) const FILE_IDS: u64 = 1 << 62;
/// A .eml file read in the background: its message, or the file's name when it can't be read.
pub(super) type FileRead = Result<Message, String>;

/// A message opened in a window of its own.
pub(super) struct ReaderWin {
    pub(super) key: u64,
    /// the message as it was when opened (with its text)
    pub(super) msg: Message,
    /// the formatted version, shown by the Edge engine in this window
    pub(super) web: Option<(wry::WebView, wry::WebContext)>,
    pub(super) failed: bool,
    pub(super) tries: u32,
    pub(super) last: Option<Rect>,
}

/// An attachment shown in a window of its own (PDF, a picture, a text).
pub(super) struct PreviewWin {
    pub(super) key: u64,
    pub(super) msg: u64,
    pub(super) index: usize,
    pub(super) name: String,
    /// the copy with its real name
    pub(super) path: String,
    pub(super) web: Option<(wry::WebView, wry::WebContext)>,
    pub(super) failed: bool,
    pub(super) tries: u32,
    pub(super) last: Option<Rect>,
}

fn invitation_actions_enabled(offline: bool, demo: bool, available: bool) -> bool {
    demo || (!offline && available)
}

#[test]
fn invitation_actions_never_contact_google_offline() {
    let mut asked = HashSet::new();
    let mut request = |offline| invitation_actions_enabled(offline, false, true) && asked.insert("meeting");
    assert!(!request(true));
    assert!(request(false));
    assert!(!request(false));
    assert!(invitation_actions_enabled(true, true, false));
}

/// The same meeting on the same day (an invitation's copy and Google's own are told so).
pub(super) fn same_meeting(a: &crate::model::Event, b: &crate::model::Event) -> bool {
    a.date == b.date && a.start == b.start && a.all_day == b.all_day && a.title == b.title
}

/// The mark after a link that shows one address and opens another site: that site, and on
/// hover what it means (as in the email page, see `webview.rs`).
fn link_warning(ui: &mut Ui, host: &str) {
    ui.label(RichText::new(format!(" {} {host}", ic::WARNING)).size(12.0).font(semibold(12.0)).color(WARN())).on_hover_text(t!("mail.reading.link_goes_elsewhere", host = host));
}

/// Attachments the app can show itself (the Edge engine shows PDFs, pictures and texts).
pub(super) fn previewable(name: &str) -> bool {
    let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
    ["pdf", "png", "jpg", "jpeg", "gif", "webp", "bmp", "svg", "txt", "log", "csv", "json", "xml", "htm", "html", "mp4", "webm", "mp3", "wav"].contains(&ext.as_str())
}

/// The tag in an attachment window's title.
pub(super) fn preview_marker(key: u64) -> String {
    format!("{}\u{2061}", crate::compose_view::marker(key))
}

/// The tag in a reading window's title, so its window can be found (different from the
/// message windows' tags).
pub(super) fn reader_marker(key: u64) -> String {
    format!("{}\u{2060}", crate::compose_view::marker(key))
}

impl MailApp {
    /// Pictures of emails read earlier are let go once they add up to a lot (they are read again
    /// from the disk cache if needed); company logos stay.
    pub(super) fn trim_pictures(&mut self) {
        let total: usize = self.images.values().map(|s| if let ImgState::Ready(b) = s { b.len() } else { 0 }).sum();
        if total < 24 * 1024 * 1024 {
            return;
        }
        self.images.retain(|k, _| k.starts_with("logo:"));
        self.html_cache = None;
        self.card_html.clear();
        // the decoded pictures the screen kept as well
        self.ctx.forget_all_images();
        crate::diag::log(format!("memory: pictures of earlier emails let go ({} MB)", total / 1_048_576));
    }

    pub(super) fn can_move_mail(&self, id: u64, folder: Folder) -> bool {
        !self.sending.contains(&id) && !self.editing_draft(id) && !self.delivery_locked(id) && folder != Folder::Outbox
            && self.msg(id).is_some_and(|m| {
                !(folder == Folder::Drafts && m.partial)
                    // The IMAP archive operation only removes the Inbox copy.
                    && (folder != Folder::Archive || (m.folder == Folder::Inbox
                        && self.account_ref(m.account).imap_host.trim().eq_ignore_ascii_case("imap.gmail.com")))
            })
    }

    pub(super) fn can_send_again(&self, id: u64) -> bool {
        self.msg(id).is_some_and(|m| !matches!(m.folder, Folder::Drafts | Folder::Outbox))
            && !self.store.reply_headers.contains_key(&id)
    }

    pub(super) fn compose_body_ready(&mut self, id: u64) -> bool {
        self.ensure_body(id);
        if self.msg(id).is_some_and(|m| !m.partial && !m.on_disk) { return true; }
        self.fetch_full_if_partial(id, true);
        self.set_status(t!("core.outbox.unreadable"));
        false
    }

    /// Makes sure a message's text is in memory (texts stay on disk until they are needed).
    pub(super) fn ensure_body(&mut self, id: u64) {
        self.unreadable_bodies.remove(&id);
        if !self.msg(id).is_some_and(|m| m.on_disk) {
            return;
        }
        // (while only the newest messages are in, the database is still being read: their
        // texts come through its reader)
        let text = match (self.db.as_mut(), &self.preview) {
            (Some(d), _) => d.text(id),
            (None, Some(r)) => r.text(id),
            (None, None) => None,
        };
        if let (Some(m), Some(text)) = (self.msg_mut(id), text) {
            m.body = text;
            m.on_disk = false;
        } else {
            self.unreadable_bodies.insert(id);
            self.set_status(t!("core.outbox.unreadable"));
        }
    }

    /// A big message stored with its header only: fetches the rest (once; the reply fills it in).
    /// After a failed try only `retry` (the person opening it) tries again.
    pub(super) fn fetch_full_if_partial(&mut self, id: u64, retry: bool) {
        let partial = self
            .msg(id)
            .filter(|m| m.partial && matches!(m.folder, Folder::Inbox | Folder::Sent))
            .and_then(|m| m.uid.map(|u| (m.account, m.folder, u)));
        if let Some(key @ (acct, folder, uid)) = partial {
            // (one waiting in a background batch is fetched at once when it is on screen: the
            // batch may have others to download before it; whichever answer comes first fills it in)
            let free = self.fetching_full.get(&key).is_none_or(|failed| *failed && retry) || self.prefetching.contains(&key);
            // (an account removed meanwhile has no sync state to index)
            let known = acct as usize <= self.store.extra.len();
            if free && known && self.account_ref(acct).can_connect() && std::env::var("POCZTA_OFFLINE").is_err() {
                self.prefetching.remove(&key);
                self.fetching_full.insert(key, false);
                self.busy += 1;
                let validity = (*self.sync_slot(acct, folder)).map_or(0, |s| s.uidvalidity);
                net::fetch_full(self.account_for(acct), acct, vec![(id, uid)], validity, folder, self.tx.clone(), self.ctx.clone());
            }
        }
    }

    /// A message shown in the reading pane for a moment counts as read (as if it had been
    /// clicked): after 1 second.
    pub(super) fn read_after_a_while(&mut self, ctx: &egui::Context, covered: bool) {
        if crate::prof::reader_on() { return; }
        const AFTER: f64 = 1.0;
        let now = self.clock();
        let shown = self.selected.filter(|&id| {
            !covered && self.module == Module::Mail && self.shot.is_none() && self.preview.is_none()
                && !self.in_background(ctx) && !self.unreadable_bodies.contains(&id)
                && self.msg(id).is_some_and(|m| !m.partial && !m.on_disk)
                && (self.read_painted == Some(id) || self.mail_view.bench_content_ready(id))
        });
        let Some(id) = shown else {
            // Pausing presentation resets a countdown, but an explicit unread mark
            // remains in effect until the selection changes.
            self.read_timer = retained_read_timer(self.read_timer, self.selected);
            return;
        };
        match self.read_timer {
            Some((t, _, _)) if t == id => {}
            _ => self.read_timer = Some((id, now, false)),
        }
        let Some((_, since, done)) = self.read_timer else { return };
        if done {
            return;
        }
        if !self.msg(id).is_some_and(|m| !m.read) {
            self.read_timer = Some((id, since, true));
            return;
        }

        // A menu action may already have queued a manual unread mark this frame.
        if self.actions.iter().any(|a| matches!(a, Action::SetRead(unread, false) if *unread == id)) {
            return;
        }
        if now - since >= AFTER {
            self.read_timer = Some((id, since, true));
            self.actions.push(Action::SetRead(id, true));
            ctx.request_repaint();
        } else {
            ctx.request_repaint_after(std::time::Duration::from_secs_f64(AFTER - (now - since) + 0.05));
        }
    }

    /// The formatted version of a message, read from the cache once and kept while it is shown.
    pub(super) fn html_blocks(&mut self, m: &Message) -> Option<Arc<Vec<html::Block>>> {
        if m.html_path.is_empty() {
            return None;
        }
        if let Some((id, b)) = &self.html_cache {
            if *id == m.id {
                return Some(b.clone());
            }
        }
        let text = std::fs::read_to_string(&m.html_path).ok()?;
        let blocks = Arc::new(html::parse(&text));
        self.html_cache = Some((m.id, blocks.clone()));
        Some(blocks)
    }

    /// The formatted version of a message outside the reading pane (a conversation card, a
    /// reading window), read and parsed once per message, not on every redraw.
    pub(super) fn card_blocks(&mut self, m: &Message) -> Option<Arc<Vec<html::Block>>> {
        if m.html_path.is_empty() {
            return None;
        }
        if let Some(b) = self.card_html.get(&m.html_path) {
            return Some(b.clone());
        }
        let b = Arc::new(html::parse(&std::fs::read_to_string(&m.html_path).ok()?));
        self.card_html.insert(m.html_path.clone(), b.clone());
        Some(b)
    }

    /// Bytes of a picture used in an email; starts a download for pictures from the web.
    pub(super) fn image_bytes(&mut self, m: &Message, src: &str) -> (String, ImgState) {
        use std::hash::{Hash, Hasher};
        let lower = src.to_lowercase();
        if let Some(cid) = lower.strip_prefix("cid:") {
            let file = m
                .inline
                .iter()
                .find(|(c, _)| c.eq_ignore_ascii_case(cid) || c.eq_ignore_ascii_case(&src[4..]))
                .map(|(_, f)| f.clone());
            let Some(file) = file else { return (src.to_string(), ImgState::Failed) };
            let key = format!("file:{file}");
            let state = self
                .images
                .entry(key.clone())
                .or_insert_with(|| match std::fs::read(&file) {
                    Ok(b) => ImgState::Ready(Arc::from(b)),
                    Err(_) => ImgState::Failed,
                })
                .clone();
            return (key, state);
        }
        if lower.starts_with("data:image/") {
            let mut h = std::collections::hash_map::DefaultHasher::new();
            src.hash(&mut h);
            let key = format!("data:{:016x}", h.finish());
            let state = self
                .images
                .entry(key.clone())
                .or_insert_with(|| {
                    use base64::Engine;
                    src.split_once(',')
                        .and_then(|(_, d)| base64::engine::general_purpose::STANDARD.decode(d.trim()).ok())
                        .map(|b| ImgState::Ready(Arc::from(b)))
                        .unwrap_or(ImgState::Failed)
                })
                .clone();
            return (key, state);
        }
        if lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("//") {
            if crate::unseen() || std::env::var_os("POCZTA_OFFLINE").is_some() {
                return (src.to_owned(), ImgState::Failed);
            }
            let url = if lower.starts_with("//") { format!("https:{src}") } else { src.to_string() };
            if !self.images.contains_key(&url) {
                self.images.insert(url.clone(), ImgState::Loading);
                net::fetch_image(url.clone(), self.img_tx.clone(), self.ctx.clone());
            }
            let state = self.images[&url].clone();
            return (url, state);
        }
        (src.to_string(), ImgState::Failed)
    }

    pub(super) fn render_html(&mut self, ui: &mut Ui, m: &Message, blocks: &[html::Block]) {
        let full_w = ui.available_width();
        let mut skip = 0usize;
        for (bi, b) in blocks.iter().enumerate() {
            if skip > 0 {
                skip -= 1;
                continue;
            }
            // pictures right after one another (e.g. social icons) go side by side
            let run = blocks[bi..].iter().take_while(|x| matches!(x, html::Block::Image { .. })).count();
            if run > 1 {
                ui.horizontal_wrapped(|ui| {
                    ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                    for x in &blocks[bi..bi + run] {
                        if let html::Block::Image { src, width, height, link, .. } = x {
                            self.picture(ui, m, src, *width, *height, link.as_ref(), full_w, true);
                        }
                    }
                });
                ui.add_space(6.0);
                skip = run - 1;
                continue;
            }
            match b {
                html::Block::Para { runs, center } => {
                    // small pictures inside the text (icons), looked up before drawing
                    let icons: Vec<Option<(String, ImgState)>> = runs.iter().map(|r| r.img.as_ref().map(|(src, _)| self.image_bytes(m, src))).collect();
                    let mut draw = |ui: &mut Ui| {
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = Vec2::new(0.0, 2.0);
                            for (ri, r) in runs.iter().enumerate() {
                                if let Some((src_w, icon)) = r.img.as_ref().map(|(_, w)| *w).zip(Some(icons[ri].clone())) {
                                    if let Some((key, ImgState::Ready(bytes))) = icon {
                                        let uri = format!("bytes://icon/{:x}", {
                                            use std::hash::{Hash, Hasher};
                                            let mut h = std::collections::hash_map::DefaultHasher::new();
                                            key.hash(&mut h);
                                            h.finish()
                                        });
                                        let img = egui::Image::from_bytes(uri, egui::load::Bytes::Shared(bytes));
                                        let img = match src_w {
                                            Some(w) => img.fit_to_exact_size(Vec2::new(w, w * 4.0)),
                                            None => img.fit_to_original_size(1.0).max_size(Vec2::new(64.0, 40.0)),
                                        };
                                        let sense = if r.link.is_some() { Sense::click() } else { Sense::hover() };
                                        let resp = ui.add(img.sense(sense));
                                        ui.add_space(4.0);
                                        if let Some(url) = &r.link {
                                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                                self.open_link(url);
                                            }
                                        }
                                    }
                                    continue;
                                }
                                let mut t = RichText::new(&r.text).size(r.size);
                                if r.bold {
                                    t = t.font(semibold(r.size));
                                }
                                if r.italic {
                                    t = t.italics();
                                }
                                match &r.link {
                                    Some(url) => {
                                        ui.add(egui::Hyperlink::from_label_and_url(t.color(r.color.map(rgb).unwrap_or(ACCENT())), url));
                                        if let Some(host) = html::link_elsewhere(&r.text, url) {
                                            link_warning(ui, &host);
                                        }
                                    }
                                    None => {
                                        ui.add(egui::Label::new(t.color(r.color.map(rgb).unwrap_or(TEXT()))).selectable(true));
                                    }
                                }
                            }
                        });
                    };
                    let links: Vec<&String> = runs.iter().filter_map(|r| r.link.as_ref()).collect();
                    // (centred text is laid out as one block: its marked link is said below it)
                    let elsewhere = if *center { runs.iter().find_map(|r| r.link.as_ref().and_then(|u| html::link_elsewhere(&r.text, u))) } else { None };
                    let has_icons = runs.iter().any(|r| r.img.is_some());
                    if has_icons {
                        // pictures in the text: drawn one by one (centred if the text is)
                        if *center {
                            ui.vertical_centered(draw);
                        } else {
                            draw(ui);
                        }
                    } else if *center && runs.len() == 1 && links.len() == 1 {
                        // a centered link on its own, e.g. a button in a newsletter
                        let r = &runs[0];
                        let mut t = RichText::new(r.text.trim()).size(r.size).color(ACCENT());
                        if r.bold {
                            t = t.font(semibold(r.size));
                        }
                        ui.vertical_centered(|ui| {
                            ui.add(egui::Hyperlink::from_label_and_url(t, links[0].as_str()));
                        });
                    } else if *center {
                        // centered text: one block of text laid out in the middle
                        let mut job = egui::text::LayoutJob::default();
                        for r in runs.iter() {
                            job.append(
                                &r.text,
                                0.0,
                                egui::TextFormat {
                                    font_id: if r.bold { semibold(r.size) } else { FontId::proportional(r.size) },
                                    color: r.color.map(rgb).unwrap_or(if r.link.is_some() { ACCENT() } else { TEXT() }),
                                    italics: r.italic,
                                    ..Default::default()
                                },
                            );
                        }
                        job.halign = Align::Center;
                        job.wrap.max_width = ui.available_width();
                        let galley = ui.painter().layout_job(job);
                        let (rect, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), galley.size().y), Sense::click());
                        ui.painter().galley(Pos2::new(rect.center().x, rect.top()), galley, TEXT());
                        if let Some(url) = links.first() {
                            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url.as_str()).clicked() {
                                self.open_link(url.as_str());
                            }
                        }
                    } else {
                        draw(ui);
                    }
                    if let (false, Some(host)) = (has_icons, &elsewhere) {
                        ui.vertical_centered(|ui| link_warning(ui, host));
                    }
                    ui.add_space(6.0);
                }
                html::Block::Rule => {
                    ui.separator();
                }
                html::Block::Table { rows, weights, border, bg, gap } => {
                    let gap = *gap;
                    let avail = ui.available_width();
                    let total: f32 = weights.iter().sum::<f32>().max(1.0);
                    let widths: Vec<f32> = weights.iter().map(|w| w / total * avail).collect();
                    let line = border.map(rgb);
                    let mut frame = Frame::new();
                    if let Some(c) = bg {
                        frame = frame.fill(rgb(*c));
                    }
                    if let Some(c) = line {
                        frame = frame.stroke(Stroke::new(1.0, c));
                    }
                    frame.show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 0.0;
                        for (ri, row) in rows.iter().enumerate() {
                            let row_resp = ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                                ui.spacing_mut().item_spacing = Vec2::ZERO;
                                let mut col = 0;
                                for cell in row {
                                    let end = (col + cell.colspan).min(widths.len());
                                    let w = widths[col.min(widths.len())..end].iter().sum::<f32>().max(24.0);
                                    col += cell.colspan;
                                    let align = if cell.center { Align::Center } else { Align::Min };
                                    ui.allocate_ui_with_layout(Vec2::new(w, 0.0), Layout::top_down(align), |ui| {
                                        ui.set_width(w);
                                        let half = (gap / 2.0) as i8;
                                        let mut f = Frame::new()
                                            .inner_margin(Margin::symmetric(8, 6))
                                            .outer_margin(Margin::same(half))
                                            .corner_radius(CornerRadius::same(if gap > 0.0 { 4 } else { 0 }));
                                        if let Some(c) = cell.bg {
                                            f = f.fill(rgb(c));
                                        }
                                        if let Some(c) = cell.border.filter(|_| gap > 0.0) {
                                            f = f.stroke(Stroke::new(1.0, rgb(c)));
                                        }
                                        f.show(ui, |ui| {
                                            ui.set_width((w - 16.0 - gap).max(8.0));
                                            ui.spacing_mut().item_spacing.y = 4.0;
                                            self.render_html(ui, m, &cell.blocks);
                                        });
                                    });
                                }
                            });
                            if let Some(c) = line {
                                if ri + 1 < rows.len() {
                                    let r = row_resp.response.rect;
                                    ui.painter().hline(r.x_range(), r.bottom(), Stroke::new(1.0, c));
                                }
                            }
                        }
                    });
                    ui.add_space(8.0);
                }
                html::Block::Boxed { blocks: inner, bg, border, .. } => {
                    let mut f = Frame::new().inner_margin(Margin::symmetric(14, 10)).corner_radius(CornerRadius::same(6));
                    if let Some(c) = bg {
                        f = f.fill(rgb(*c));
                    }
                    if let Some(c) = border {
                        f = f.stroke(Stroke::new(1.0, rgb(*c)));
                    }
                    f.show(ui, |ui| {
                        ui.set_width(ui.available_width());
                        self.render_html(ui, m, inner);
                    });
                    ui.add_space(6.0);
                }
                html::Block::Image { src, width, height, link, center } => {
                    if *center {
                        ui.vertical_centered(|ui| self.picture(ui, m, src, *width, *height, link.as_ref(), full_w, false));
                    } else {
                        self.picture(ui, m, src, *width, *height, link.as_ref(), full_w, false);
                    }
                    ui.add_space(6.0);
                }
            }
        }
    }

    /// One picture of an email: at the width the email asks for, else at its own size (never
    /// stretched); a placeholder while it downloads; opens its link when clicked.
    #[allow(clippy::too_many_arguments)]
    /// `in_row`: side by side with other pictures (no extra room below, the row has its height).
    pub(super) fn picture(&mut self, ui: &mut Ui, m: &Message, src: &str, width: Option<f32>, height: Option<f32>, link: Option<&String>, full_w: f32, in_row: bool) {
        let (key, state) = self.image_bytes(m, src);
        let max_w = width.unwrap_or(full_w).min(full_w);
        let resp = match &state {
            ImgState::Ready(bytes) => {
                let uri = format!("bytes://mail/{:x}", {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    key.hash(&mut h);
                    h.finish()
                });
                let img = egui::Image::from_bytes(uri, egui::load::Bytes::Shared(bytes.clone()));
                let img = match width {
                    Some(_) => img.fit_to_exact_size(Vec2::new(max_w, 4000.0)),
                    None => img.fit_to_original_size(1.0).max_width(max_w),
                }
                .sense(if link.is_some() { Sense::click() } else { Sense::hover() });
                // room to grow downwards: inside table cells the space starts with no
                // height, and a picture fitted to it would shrink to nothing
                if in_row {
                    Some(ui.add(img))
                } else {
                    Some(ui.allocate_ui(Vec2::new(max_w, 4000.0), |ui| ui.add(img)).inner)
                }
            }
            ImgState::Loading => {
                let h = height.map(|h| h * (max_w / width.unwrap_or(max_w)).min(1.0)).unwrap_or(60.0).clamp(20.0, 400.0);
                let (r, _) = ui.allocate_exact_size(Vec2::new(max_w.min(320.0), h), Sense::hover());
                ui.painter().rect_filled(r, CornerRadius::same(4), SURFACE());
                ui.painter().text(r.center(), Align2::CENTER_CENTER, "🖼", FontId::proportional(18.0), MUTED());
                None
            }
            ImgState::Failed => None,
        };
        if let (Some(resp), Some(url)) = (resp, link) {
            if resp.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(url).clicked() {
                self.open_link(url);
            }
        }
    }

    pub(super) fn reading_pane(&mut self, ui: &mut Ui) {
        if let Some(id) = self.selected.filter(|id| !self.unreadable_bodies.contains(id)) {
            self.ensure_body(id);
        }
        if self.selected.is_some_and(|id| self.unreadable_bodies.contains(&id)) {
            ui.colored_label(FLAG, t!("core.outbox.unreadable"));
        }
        let p_clone = crate::prof::span("  reading: copy message");
        let m_opt = self.selected.and_then(|id| self.msg(id)).cloned().map(|mut m| {
            if let Some(page) = self.translations.get(&m.id).filter(|_| self.show_translated.contains(&m.id)) {
                m.html_path = page.clone();
            }
            m
        });
        drop(p_clone);
        let Some(m) = m_opt else {
            ui.centered_and_justified(|ui| {
                ui.label(RichText::new(t!("mail.reading.pick_message")).color(MUTED()));
            });
            return;
        };
        if self.thread_for != Some(m.id) {
            // another message opened: its conversation starts folded, the message itself open
            self.thread_for = Some(m.id);
            self.thread_unfolded.clear();
            self.thread_open = None;
            self.main_folded = false;
            // (no "copied" mark carried over to a spot of the new message, and no menu of the
            // old one left open: its place would now act on, or copy from, this one)
            ui.data_mut(|d| d.remove::<egui::Id>(id("copied-spot")));
            egui::Popup::close_all(ui.ctx());
        }
        Frame::new().inner_margin(Margin { left: 20, right: 20, top: 12, bottom: 10 }).show(ui, |ui| {
            // the pane's own width: whatever is above the text, the text keeps this place
            let pane_x = ui.max_rect().x_range();
            // Subject line with chips on the right.
            let (hr, _) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 32.0), Sense::hover());
            let mut right = hr.right();
            if m.flagged {
                let txt = t!("mail.reading.important_chip");
                let w = text_width(ui, &txt, FontId::proportional(13.0)) + 18.0;
                // (the same height and corners as the tag chips and "+ Tag" beside it)
                let chip = Rect::from_min_size(Pos2::new(right - w, hr.top() + 5.0), Vec2::new(w, 22.0));
                let cr = ui.interact(chip, id(("chip", m.id)), Sense::click());
                ui.painter().rect_filled(chip, CornerRadius::same(4), IMPORTANT());
                ui.painter().text(chip.center(), Align2::CENTER_CENTER, &*txt, FontId::proportional(13.0), if crate::theme::is_dark() { Color32::from_rgb(0xFF, 0xDF, 0x80) } else { Color32::from_rgb(0x22, 0x22, 0x22) });
                if cr.on_hover_text(t!("mail.reading.remove_flag")).clicked() {
                    self.actions.push(Action::ToggleFlag(m.id));
                }
                right -= w + 8.0;
            }
            // "+ Tag": choose this message's tags.
            {
                let add_tag = t!("mail.reading.add_tag");
                let w = text_width(ui, &add_tag, FontId::proportional(13.0)) + 14.0;
                let r = Rect::from_min_size(Pos2::new(right - w, hr.top() + 5.0), Vec2::new(w, 22.0));
                let resp = ui.interact(r, id(("add-tag", m.id)), Sense::click());
                let p = ui.painter();
                p.rect_stroke(
                    r,
                    CornerRadius::same(4),
                    Stroke::new(1.0, if resp.hovered() { ACCENT() } else { BORDER() }),
                    egui::StrokeKind::Inside,
                );
                p.text(r.center(), Align2::CENTER_CENTER, &*add_tag, FontId::proportional(13.0), if resp.hovered() { ACCENT() } else { MUTED() });
                let resp = resp.on_hover_text(t!("mail.reading.add_tag_tip"));
                let mid = m.id;
                egui::Popup::menu(&resp).show(|ui| self.tag_menu(ui, mid));
                right -= w + 6.0;
            }
            // The message's tags, right to left, as long as the subject keeps some room.
            // Clicking a tag shows all messages with it; its ✕ takes it off this message.
            for l in m.labels.iter().rev() {
                let shown = format!("{}   ✕", display_label(l));
                let w = text_width(ui, &shown, FontId::proportional(13.0)).min(180.0) + 12.0;
                if right - w < hr.left() + 200.0 {
                    break;
                }
                let pos = Pos2::new(right - w, hr.top() + 6.0);
                let used = tag_chip(ui.painter(), pos, &shown, 13.0, 192.0);
                let x_rect = Rect::from_min_size(Pos2::new(pos.x + used - 20.0, pos.y), Vec2::new(20.0, 20.0));
                let name_rect = Rect::from_min_size(pos, Vec2::new(used - 20.0, 20.0));
                if ui.interact(x_rect, id(("tag-x", m.id, l.as_str())), Sense::click()).on_hover_text(t!("mail.reading.tag_remove_tip")).clicked() {
                    self.actions.push(Action::RemoveTag(m.id, l.clone()));
                }
                if ui.interact(name_rect, id(("tag", m.id, l.as_str())), Sense::click()).on_hover_text(t!("mail.reading.tag_show_tip")).clicked() {
                    // an own folder's label opens that folder (every account's mail)
                    match self.prefs.my_folders.iter().find(|f| same_label(f, l)) {
                        Some(f) => {
                            self.label_filter = f.clone();
                            self.view = MailView::Mine;
                        }
                        None => {
                            self.label_filter = l.clone();
                            self.view = MailView::Label;
                        }
                    }
                    self.search.clear();
                }
                right -= used + 6.0;
            }
            let subject_room = right - hr.left() - 8.0;
            let subject_w = line_f(ui.painter(), Pos2::new(hr.left(), hr.top() + 4.0), &m.subject, semibold(18.0), TEXT(), subject_room).min(subject_room);
            if !m.subject.trim().is_empty() && subject_w > 0.0 {
                let sr = ui.interact(Rect::from_min_size(hr.min, Vec2::new(subject_w, hr.height())), id(("subject", m.id)), Sense::click());
                copy_spot(ui, &sr, &m.subject, || vec![(t!("mail.reading.copy_subject").into_owned(), m.subject.clone())]);
            }
            ui.add_space(10.0);
            // earlier messages of this conversation, folded to one line each
            let p_thread = crate::prof::span("  reading: conversation");
            let in_thread = self.thread_cards(ui, &m);
            drop(p_thread);
            if in_thread && self.main_folded {
                // the open message folded to one line as well; a click brings it back
                if self.thread_card(ui, &m, false) {
                    self.main_folded = false;
                }
                // the newer ones (e.g. the reply just sent) below it, as with the message open
                self.later_cards(ui, m.id);
                return;
            }
            if in_thread {
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, BORDER()));
                ui.add_space(4.0);
            }

            // Sender line (in a conversation, a click on it folds the message to one line; on the
            // sender and the addresses a click copies instead).
            let answered_at = self.answered.1.get(&m.id).copied();
            let forward_note = self
                .forwarded
                .get(&m.id)
                .and_then(|f| self.msg(*f))
                .map(|f| t!("mail.reading.forwarded_note", date = i18n::short_day_month(f.date.date()), time = f.date.format("%H:%M"), to = short_people(&f.to)).into_owned());
            let to_people = people_in(&m.to);
            let cc_people = people_in(&m.cc);
            let has_notes = answered_at.is_some() || forward_note.is_some();
            // a narrow pane: the icon row (~285 px) leaves too little room, the address goes under it
            let narrow = ui.available_width() - 72.0 - 285.0 < 80.0;
            let addr_dy = if narrow { 30.0 } else { 0.0 };
            let head_h = 54.0 + addr_dy + if cc_people.is_empty() { 0.0 } else { 22.0 } + if has_notes { 22.0 } else { 0.0 };
            let (sr, sender_resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), head_h), Sense::click());
            // a double click on the sender line opens the message in a window of its own
            if sender_resp.double_clicked() {
                self.actions.push(Action::OpenWindow(m.id));
                self.main_folded = false;
            }
            if in_thread {
                // folding hint drawn on the line itself (a pop-up hint would hide under the email)
                if sender_resp.hovered() {
                    ui.painter().rect_filled(sr.expand2(Vec2::new(6.0, 2.0)), CornerRadius::same(6), SURFACE());
                    ui.painter().text(
                        Pos2::new(sr.center().x, sr.bottom() - 2.0),
                        Align2::CENTER_BOTTOM,
                        t!("mail.reading.fold_hint"),
                        FontId::proportional(11.5),
                        MUTED(),
                    );
                }
                if sender_resp.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                    self.main_folded = true;
                }
            }
            self.avatar_or_logo(ui, Pos2::new(sr.left() + 24.0, sr.top() + 26.0), 24.0, &m.from_name, &m.from_addr);
            // one way of writing it, whatever the day: "09-11-2026 19:46" (as the owner wants)
            let when = format!("{} {}", i18n::date(m.date.date()), m.date.format("%H:%M"));
            let tw =text_width(ui, &when, FontId::proportional(15.0));
            ui.painter().text(Pos2::new(sr.right(), sr.top() + 4.0), Align2::RIGHT_TOP, &when, FontId::proportional(15.0), TEXT());
            let text_w = sr.width() - 70.0 - tw - 12.0;
            let full_w = sr.width() - 70.0;
            // the address next to the name: a name can claim anything, the address is what to check.
            // Short of room the part before "@" goes first, then the name (it is in the hint and the
            // avatar), so the domain stays whole.
            let small = FontId::proportional(13.5);
            let addr = if m.from_addr.is_empty() || m.from_addr == m.from_name { String::new() } else { format!("<{}>", m.from_addr) };
            let short = m.from_addr.rsplit_once('@').filter(|_| !addr.is_empty()).map(|(_, d)| format!("<…@{d}>")).unwrap_or_else(|| addr.clone());
            let name_full = text_width(ui, &m.from_name, semibold(15.0));
            // a sender with no name: the address is the name, and keeps its domain the same way
            let name = match m.from_addr.rsplit_once('@') {
                Some((_, d)) if m.from_name == m.from_addr && name_full > text_w => format!("…@{d}"),
                _ => m.from_name.clone(),
            };
            let addr_full = if addr.is_empty() { 0.0 } else { text_width(ui, &addr, small.clone()) + 6.0 };
            // (no room even for "<…@domain>": the name alone, cut, as before)
            let addr = if text_w - 6.0 < 34.0 { String::new() } else if name_full + addr_full <= text_w { addr } else { short };
            let addr_need = if addr.is_empty() { 0.0 } else { (text_width(ui, &addr, small.clone()) + 6.0).min(text_w).max(0.0) };
            // (no room left for the name: none at all rather than a lone "…")
            let name_w = if text_w - addr_need < 16.0 { 0.0 } else { line_f(ui.painter(), Pos2::new(sr.left() + 60.0, sr.top() + 4.0), &name, semibold(15.0), ACCENT(), text_w - addr_need) };
            let addr_room = text_w - name_w - 6.0;
            let addr_w = if addr.is_empty() || addr_room < 34.0 { 0.0 } else { line_f(ui.painter(), Pos2::new(sr.left() + 66.0 + name_w, sr.top() + 6.0), &addr, small, MUTED(), addr_room) + 6.0 };
            let who = ui.interact(Rect::from_min_size(Pos2::new(sr.left() + 60.0, sr.top() + 2.0), Vec2::new(name_w + addr_w, 22.0)), id(("from-line", m.id)), if m.from_addr.trim().is_empty() { Sense::hover() } else { Sense::click() });
            let from_full = if m.from_name.is_empty() || m.from_name == m.from_addr { m.from_addr.clone() } else { format!("{} <{}>", m.from_name, m.from_addr) };
            if m.from_addr.trim().is_empty() {
                hint_above(ui, &who, &from_full);
            } else {
                copy_spot(ui, &who, &from_full, || person_copies(&m.from_name, &m.from_addr));
            }
            // (a double click there still opens the message in a window of its own)
            if who.double_clicked() {
                self.actions.push(Action::OpenWindow(m.id));
                self.main_folded = false;
            }
            let rcpt_key = egui::Id::new(("rcpt-open", m.id));
            let rcpt_open = ui.data(|d| d.get_temp::<bool>(rcpt_key)).unwrap_or(false);
            // (the names are fitted to the room left by the buttons, below)
            let _ = full_w;
            // What to do with it, in a row of its own: answering first, as buttons with words;
            // the smaller tools as icons on the right.
            let marked = self.prefs.no_reply_needed.contains(&m.id);
            let offer = marked || self.waits_for_reply(&m);
            let nr_tip = if marked { t!("mail.reading.no_reply_marked") } else { t!("mail.reading.no_reply_offer") };
            let icon_rect = Rect::from_min_max(Pos2::new(sr.right() - 420.0, sr.top() + 26.0), Pos2::new(sr.right() + 6.0, sr.top() + 56.0));
            let buttons = ui.scope_builder(egui::UiBuilder::new().max_rect(icon_rect).layout(Layout::right_to_left(Align::Center)), |ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    let icon = |ui: &mut Ui, k: usize, glyph: &str, tip: &str| -> egui::Response {
                        let (_, rr) = ui.allocate_space(Vec2::splat(28.0));
                        let resp = ui.interact(
                            rr,
                            ui.scope_id().with(("mail-action", m.id, m.folder, k, glyph, k == 5 && marked, k == 7 && m.flagged)),
                            Sense::click(),
                        );
                        if resp.hovered() {
                            ui.painter().rect_filled(rr, CornerRadius::same(5), HOVER());
                        }
                        if k == 5 {
                            // a tick: no reply needed (coloured when marked)
                            let col = if marked { Color32::from_rgb(0x8E, 0x5B, 0xD0) } else { MUTED() };
                            ui.painter().text(rr.center(), Align2::CENTER_CENTER, ic::CHECK, FontId::proportional(16.0), col);
                        } else if k == 7 && m.flagged {
                            paint_icon(ui.painter(), rr.center(), glyph, 16.0, FLAG);
                        } else {
                            paint_icon(ui.painter(), rr.center(), glyph, 16.0, MUTED());
                        }
                        // the hint goes above the button: below it the formatted email would cover it
                        hint_above(ui, &resp, tip);
                        resp
                    };
                    let more = icon(ui, 0, ic::MORE, &t!("mail.reading.more"));
                    let (mid, read, flagged) = (m.id, m.read, m.flagged);
                    if std::env::var("POCZTA_START").as_deref() == Ok("menu") && self.clock() > 4.0 {
                        // test picture: the menu open over the email
                        use std::sync::atomic::{AtomicBool, Ordering};
                        static OPENED: AtomicBool = AtomicBool::new(false);
                        if !OPENED.swap(true, Ordering::Relaxed) {
                            egui::Popup::open_id(ui.ctx(), egui::Popup::default_response_id(&more));
                        }
                    }
                    egui::Popup::menu(&more).show(|ui| self.message_menu(ui, mid, read, flagged));
                    // what to do with the message (delete also on the top bar), next to "more"
                    if !self.sending.contains(&mid) && !self.editing_draft(mid) && icon(ui, 8, ic::DELETE, &t!("mail.reading.delete_tip")).clicked() {
                        self.actions.push(Action::Delete(mid));
                    }
                    if m.folder == Folder::Trash {
                        // (archiving from the bin means nothing to the server: back to the inbox instead)
                        if icon(ui, 9, ic::UNDO, &t!("mail.reading.restore")).clicked() {
                            self.actions.push(Action::Move(mid, Folder::Inbox));
                        }
                    } else if self.can_move_mail(mid, Folder::Archive) && icon(ui, 9, ic::ARCHIVE, &t!("mail.reading.archive")).clicked() {
                        self.actions.push(Action::Move(mid, Folder::Archive));
                    }
                    if icon(ui, 7, ic::FLAG, &if flagged { t!("mail.reading.remove_flag") } else { t!("mail.reading.flag") }).clicked() {
                        self.actions.push(Action::ToggleFlag(mid));
                    }
                    let (g, t) = if read { (ic::MAIL, t!("mail.reading.mark_unread")) } else { (ic::MAIL_OPEN, t!("mail.reading.mark_read")) };
                    if icon(ui, 10, g, &t).clicked() {
                        self.actions.push(Action::SetRead(mid, !read));
                    }
                    // (link for AI and translation: in "more", so the row never changes with the width)
                    if offer && icon(ui, 5, "", &nr_tip).clicked() {
                        self.actions.push(Action::NoReplyNeeded(m.id, !marked));
                    }
                    // answering apart from the rest, so a quick reply never hits "delete"
                    ui.add_space(6.0);
                    let (sep, _) = ui.allocate_exact_size(Vec2::new(1.0, 18.0), Sense::hover());
                    ui.painter().vline(sep.center().x, sep.y_range(), Stroke::new(1.0, BORDER()));
                    ui.add_space(6.0);
                    if icon(ui, 2, ic::FORWARD, &t!("mail.reading.forward")).clicked() {
                        self.actions.push(Action::Forward(m.id));
                    }
                    if icon(ui, 1, ic::REPLY_ALL, &t!("mail.reading.reply_all")).clicked() {
                        self.actions.push(Action::Reply(m.id, true));
                    }
                    // replying: a plain icon like the others, the first of the row
                    let reply = icon(ui, 6, ic::REPLY, &t!("mail.reading.reply_ctrl"));
                    if reply.clicked() {
                        self.actions.push(Action::Reply(m.id, false));
                    }
                    reply.rect.left()
                });
            // the icon row put the cursor under itself: what follows goes under the whole header
            ui.advance_cursor_after_rect(sr.union(buttons.response.rect));
            // the address line (and when you answered) up to the buttons, never under them
            let buttons_left = buttons.inner.min(buttons.response.rect.left());
            let room = if narrow { sr.right() - (sr.left() + 60.0) } else { (buttons_left - (sr.left() + 60.0) - 12.0).max(40.0) };
            let to_line = fit_names(ui, &t!("mail.reading.to_lower"), &to_people, room);
            let cc_line = fit_names(ui, &t!("mail.reading.cc_label"), &cc_people, room);
            line(ui.painter(), Pos2::new(sr.left() + 60.0, sr.top() + 28.0 + addr_dy), &to_line, 13.5, MUTED(), room);
            let mut rows = vec![(sr.top() + 26.0 + addr_dy, &to_line, &to_people)];
            let mut next_y = sr.top() + 50.0 + addr_dy;
            if !cc_people.is_empty() {
                line(ui.painter(), Pos2::new(sr.left() + 60.0, next_y), &cc_line, 13.5, MUTED(), room);
                rows.push((next_y - 2.0, &cc_line, &cc_people));
                next_y += 22.0;
            }
            // a pointer on a line shows its people's addresses; a line with more people than shown
            // shows everyone on a click (and folds them again), any other line copies them
            for (k, (top, text, people)) in rows.into_iter().enumerate() {
                // (its own "+N", not the other line's: unfolded, the other line still copies)
                let more = text.contains("  +");
                let w = text_width(ui, text, FontId::proportional(13.5)).min(room);
                let area = Rect::from_min_size(Pos2::new(sr.left() + 60.0, top), Vec2::new(w, 22.0));
                let r = ui.interact(area, id(("rcpt-line", m.id, k)), if more || people.iter().any(|(_, a)| !a.trim().is_empty()) { Sense::click() } else { Sense::hover() });
                let mut hint = people.iter().map(|(n, a)| if n == a { a.clone() } else { format!("{n} — {a}") }).collect::<Vec<_>>().join("\n");
                // a click copies the line's addresses (one person: also with the name on a right
                // click); people without an address are left out
                let addressed = || people.iter().filter(|(_, a)| !a.trim().is_empty());
                let items = || {
                    let mut items = match addressed().collect::<Vec<_>>().as_slice() {
                        [(n, a)] => person_copies(n, a),
                        many => vec![(t!("mail.reading.copy_all").into_owned(), many.iter().map(|(_, a)| a.as_str()).collect::<Vec<_>>().join(", "))],
                    };
                    // shortcut: the first 10 people one by one (a menu that fits a small window);
                    // the unfolded list copies anyone
                    if addressed().nth(1).is_some() {
                        items.extend(addressed().take(10).map(|(_, a)| (t!("mail.reading.copy_one", addr = a).into_owned(), a.clone())));
                    }
                    items
                };
                let any = addressed().next().is_some();
                if more {
                    hint += &if rcpt_open { t!("mail.reading.rcpt_fold") } else { t!("mail.reading.rcpt_unfold") };
                    hint_above(ui, &r, &hint);
                    if any {
                        copy_menu(&r, items);
                    }
                    if r.clone().on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                        ui.data_mut(|d| d.insert_temp(rcpt_key, !rcpt_open));
                    }
                } else if any {
                    copy_spot(ui, &r, &hint, items);
                } else {
                    hint_above(ui, &r, &hint);
                }
                // (a line that copies took the header's double click: it still opens the window)
                if !more && r.double_clicked() {
                    self.actions.push(Action::OpenWindow(m.id));
                    self.main_folded = false;
                }
            }
            // a line of its own under the address: when you answered, when you forwarded it and to whom
            let mut notes: Vec<String> = vec![];
            if let Some(when) = answered_at {
                notes.push(t!("mail.reading.replied_note", date = i18n::short_day_month(when.date()), time = when.format("%H:%M")).into_owned());
            }
            if let Some(n) = forward_note {
                notes.push(n);
            }
            if !notes.is_empty() {
                line(ui.painter(), Pos2::new(sr.left() + 60.0, next_y), &notes.join("   ·   "), 12.5, Color32::from_rgb(0x8E, 0x5B, 0xD0), room);
            }
            // everyone it was sent to and copied to: only when unfolded (the lines above show the first few)
            if rcpt_open {
                recipients_row(ui, m.id, &m.to, &m.cc, 60.0, true);
            }
            if m.folder == Folder::Drafts {
                ui.add_space(4.0);
                if ui.add(egui::Button::new(RichText::new(t!("mail.reading.edit_draft")).color(Color32::WHITE)).fill(ACCENT())).clicked() {
                    self.actions.push(Action::EditDraft(m.id));
                }
            }
            if !m.attachments.is_empty() {
                ui.add_space(6.0);
                // Attachments as chips in rows of the pane's width: a long name is shortened, a chip
                // that doesn't fit goes to the next row (nothing pushes the text aside).
                let width = pane_x.max - pane_x.min;
                let font = FontId::proportional(14.0);
                let mut chips: Vec<(usize, String, String, f32)> = Vec::new();
                for (i, a) in m.attachments.iter().enumerate() {
                    let file = m.attachment_files.get(i).filter(|f| std::path::Path::new(f).exists());
                    let size = file.and_then(|f| std::fs::metadata(f).ok()).map(|md| human_size(md.len())).unwrap_or_default();
                    let room = ((width - 12.0) / 2.0 - 52.0).clamp(80.0, 300.0);
                    let label = fit_name(ui, a, &size, &font, room);
                    let w = text_width(ui, &label, font.clone()) + 52.0;
                    chips.push((i, label, a.clone(), w));
                }
                let mut rows: Vec<Vec<(usize, String, String, f32)>> = vec![vec![]];
                let mut x = 0.0;
                for c in chips {
                    if x > 0.0 && x + c.3 > width {
                        rows.push(vec![]);
                        x = 0.0;
                    }
                    x += c.3 + 6.0;
                    rows.last_mut().unwrap().push(c);
                }
                let files_key = egui::Id::new(("files-open", m.id));
                let files_open = ui.data(|d| d.get_temp::<bool>(files_key)).unwrap_or(false);
                let total_rows = rows.len();
                let shown_rows = if files_open { total_rows } else { total_rows.min(2) };
                let hidden: usize = rows.iter().skip(shown_rows).map(|r| r.len()).sum();
                let mut flip = false;
                for (ri, row) in rows.into_iter().take(shown_rows).enumerate() {
                    let last = ri + 1 == shown_rows;
                    ui.horizontal(|ui| {
                        ui.set_max_width(width);
                        ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                        for (i, label, name, _) in row {
                            Frame::new()
                                .stroke(Stroke::new(1.0, BORDER()))
                                .corner_radius(CornerRadius::same(4))
                                .inner_margin(Margin { left: 2, right: 2, top: 0, bottom: 0 })
                                .show(ui, |ui| {
                                    ui.spacing_mut().item_spacing.x = 2.0;
                                    let can_preview = previewable(&name);
                                    let open = ui.add(egui::Button::new(RichText::new(&label).color(TEXT())).frame(false).wrap_mode(egui::TextWrapMode::Extend));
                                    let tip = if can_preview { t!("mail.reading.attach_preview", name = name) } else { t!("mail.reading.attach_no_preview", name = name) };
                                    hint_above(ui, &open, &tip);
                                    let (sep, _) = ui.allocate_exact_size(Vec2::new(9.0, 18.0), Sense::hover());
                                    ui.painter().vline(sep.center().x, sep.y_range(), Stroke::new(1.0, BORDER()));
                                    let save = ui.add(egui::Button::new(RichText::new(ic::DOWNLOAD).size(14.0).color(ACCENT())).frame(false));
                                    hint_above(ui, &save, &t!("mail.reading.save_downloads"));
                                    if open.clicked() {
                                        self.actions.push(if can_preview { Action::PreviewAttachment(m.id, i) } else { Action::SaveAttachment(m.id, i) });
                                    }
                                    if save.clicked() {
                                        self.actions.push(Action::SaveAttachment(m.id, i));
                                    }
                                });
                        }
                        // the rest of the files: behind "+N więcej" (and back with "Zwiń")
                        if last && (hidden > 0 || (files_open && total_rows > 2)) {
                            let more = if hidden > 0 { t!("mail.reading.more_hidden", n = hidden) } else { t!("mail.reading.collapse") };
                            let r = ui.add(egui::Label::new(RichText::new(more).size(13.0).color(ACCENT()).underline()).sense(Sense::click()));
                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                flip = true;
                            }
                        }
                    });
                }
                if flip {
                    ui.data_mut(|d| d.insert_temp(files_key, !files_open));
                }
            }
            self.invitation_bar(ui, &m);
            ui.add_space(12.0);
            // (over a message with its header only too: the server's results are in the header)
            self.phish_banner(ui, &m);
            self.code_bar(ui, &m);
            // A big message stored with its header only: the rest is on its way (or it couldn't be had).
            if m.partial && m.body.is_empty() && m.html_path.is_empty() {
                ui.add_space(20.0);
                self.fetch_full_if_partial(m.id, false);
                let state = m.uid.and_then(|u| self.fetching_full.get(&(m.account, m.folder, u)).copied());
                ui.horizontal_wrapped(|ui| {
                    if state == Some(false) {
                        ui.add(egui::Spinner::new().size(14.0).color(ACCENT()));
                        ui.label(RichText::new(t!("mail.reading.downloading_full")).color(MUTED()));
                    } else {
                        ui.label(RichText::new(t!("mail.reading.full_not_downloaded")).color(MUTED()));
                        // (only after a try that failed: otherwise there is nothing it could do)
                        if state == Some(true) && ui.link(t!("ui.sidebar.retry")).clicked() {
                            self.fetch_full_if_partial(m.id, true);
                        }
                    }
                });
                return;
            }
            // Translation into Polish: on its way, done (with a way back to the original), or failed.
            let busy = self.translating.contains_key(&m.id);
            let shown_tr = self.show_translated.contains(&m.id) && self.translations.contains_key(&m.id);
            let failed = self.translate_error.as_ref().filter(|(id, _)| *id == m.id).map(|(_, e)| e.clone());
            if busy || shown_tr || failed.is_some() {
                ui.horizontal(|ui| {
                    if busy {
                        ui.label(RichText::new(t!("mail.reading.translating")).size(13.0).color(ACCENT()));
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
                    } else if shown_tr {
                        ui.label(RichText::new(t!("mail.reading.translated")).size(13.0).color(Color32::from_rgb(0x8E, 0x5B, 0xD0)));
                        if ui.link(RichText::new(t!("mail.reading.show_original")).size(13.0)).clicked() {
                            self.actions.push(Action::Translate(m.id));
                        }
                    } else if let Some(e) = &failed {
                        ui.label(RichText::new(t!("mail.reading.translate_failed", error = e)).size(13.0).color(FLAG));
                    }
                });
                ui.add_space(6.0);
            }
            // Formatted emails: drawn by the app itself (Blitz), in this framed area.
            // (drawn by the app's own engine only on request: POCZTA_BLITZ; Edge lays emails out
            // exactly like a browser, as the original app's Chromium does)
            if !m.html_path.is_empty() && std::env::var("POCZTA_BLITZ").is_ok() {
                let mut rect = ui.available_rect_before_wrap();
                rect.min.x = pane_x.min;
                rect.max.x = pane_x.max;
                ui.allocate_rect(rect, Sense::hover());
                self.email_view(ui, &m, rect.shrink(2.0));
                return;
            }
            // (the browser window, kept as a fallback: POCZTA_BROWSER_VIEW)
            if !m.html_path.is_empty() && (self.shot.is_none() || std::env::var("POCZTA_WEBTEST").is_ok()) && !self.mail_view.content_failed(m.id) && std::env::var("POCZTA_BLITZ").is_err() {
                let mut rect = ui.available_rect_before_wrap();
                // always the pane's width, from its left edge
                rect.min.x = pane_x.min;
                rect.max.x = pane_x.max;
                // the newer messages of the conversation below it (never under the email view)
                let below = self.later_height(m.id);
                rect.max.y -= below.min((rect.height() - 96.0).max(0.0));
                let visible = rect.shrink(2.0).intersect(ui.clip_rect());
                if !visible.is_positive() {
                    self.later_cards(ui, m.id);
                    return;
                }
                ui.allocate_rect(rect, Sense::hover());
                self.web_target = Some((m.id, visible));
                // a menu is open: the email is shown as a picture (the menu lies over it)
                if self.menu_open {
                    if let Some((sid, tex)) = &self.mail_shot {
                        if *sid == m.id {
                            ui.painter().image(tex.id(), rect.shrink(2.0), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        }
                    }
                }
                self.later_cards(ui, m.id);
                return;
            }
            let blocks = self.html_blocks(&m);
            egui::ScrollArea::vertical().id_salt(("body", m.id)).auto_shrink([false, false]).show(ui, |ui| {
                let body = Frame::new()
                    .inner_margin(Margin { left: 4, right: 4, top: 14, bottom: 18 })
                    .show(ui, |ui| {
                        // lines of about 75 characters, easy to read on a wide pane
                        ui.set_width(ui.available_width().min(600.0));
                        match &blocks {
                            Some(b) if !b.is_empty() => self.render_html(ui, &m, b),
                            _ => {
                                ui.add(egui::Label::new(RichText::new(&m.body).size(14.5).color(TEXT())).selectable(true).wrap());
                            }
                        }
                        ui.min_rect()
                    });
                if ui.is_rect_visible(body.inner) && (m.html_path.is_empty() || !m.body.trim().is_empty() || blocks.as_ref().is_some_and(|b| !b.is_empty())) {
                    self.read_painted = Some(m.id);
                }
                // the newer messages of the conversation, folded, after the text
                self.later_cards(ui, m.id);
                ui.add_space(10.0);
            });
        });
    }

    /// An invitation's meeting goes into the calendar by itself, answered or not (and out of it
    /// when the organiser calls it off or it was declined here). Google's own copy of the same
    /// meeting takes its place when there is one. `file`: the email's calendar file, read once.
    pub(super) fn invitation_to_calendar(&mut self, file: &str) -> Option<crate::gcal::Invitation> {
        if let Some(known) = self.invites.get(file) {
            return known.clone();
        }
        let ics = std::fs::read_to_string(file).unwrap_or_default();
        let Some(mut inv) = crate::gcal::invitation(&ics).filter(|i| i.asks || i.cancelled) else {
            self.invites.insert(file.to_string(), None);
            return None;
        };
        let key = inv.key();
        // an answer sent by email in an earlier run
        if let Some((_, a)) = self.prefs.invite_answers.iter().find(|(k, _)| *k == key) {
            self.invite_said.entry(key.clone()).or_insert_with(|| a.clone());
        }
        // Only the newest word about a meeting changes the calendar or is answered: an older
        // email opened later (or one not from its organiser) is only shown.
        let known = self.prefs.invite_versions.iter().find(|v| v.0 == inv.uid);
        // (one day of a series has a version of its own: only its organiser is checked)
        let newer = known.is_none_or(|(_, seq, stamp, org)| (org.is_empty() || org.eq_ignore_ascii_case(&inv.organizer)) && (inv.instance() || (inv.version.0, &inv.version.1) >= (*seq, stamp)));
        inv.stale = !newer;
        self.invites.insert(file.to_string(), Some(inv.clone()));
        if !newer {
            return Some(inv);
        }
        let before = self.store.events.len();
        let mut changed = false;
        if inv.instance() {
            // one day of a repeating meeting: the series stays as it is; that day goes when it is called off
            if inv.cancelled {
                let day = inv.day();
                self.store.events.retain(|e| e.id != crate::gcal::invite_id(&inv.uid, day));
            }
        } else {
            let version = (inv.uid.clone(), inv.version.0, inv.version.1.clone(), inv.organizer.clone());
            changed = known != Some(&version);
            if changed {
                self.prefs.invite_versions.retain(|v| v.0 != inv.uid);
                self.prefs.invite_versions.push(version);
                let over = self.prefs.invite_versions.len().saturating_sub(200);
                self.prefs.invite_versions.drain(..over);
                // emails of this meeting already shown in this run are older now: only shown
                for i in self.invites.values_mut().flatten() {
                    if i.uid == inv.uid && !i.instance() && i.version < inv.version {
                        i.stale = true;
                    }
                }
            }
            // (the same version already in the calendar stays as it is, days called off since included)
            // shortcut: a series without an end then shows 400 days from its first reading; upgrade
            // if open-ended meetings from accounts without Google Calendar run out
            if changed || inv.cancelled || !self.store.events.iter().any(|e| e.id == crate::gcal::invite_id(&inv.uid, e.date)) {
                self.store.events.retain(|e| e.id != crate::gcal::invite_id(&inv.uid, e.date));
                // (a meeting Google has, answered or declined, is shown as Google has it)
                if !inv.cancelled && self.invite_said.get(&key).map(String::as_str) != Some("declined") && !self.gcal_uids.contains(&inv.uid) {
                    for e in crate::gcal::invite_events(&ics, Local::now().date_naive()) {
                        if !self.store.events.iter().any(|x| x.google && same_meeting(x, &e)) {
                            self.store.events.push(e);
                        }
                    }
                }
            }
        }
        // (put back as it was is a change too: a meeting moved is reminded of at its new time)
        if self.store.events.len() != before || changed {
            self.save_now = true;
            self.touched = true;
            self.remind_next = 0.0;
        }
        Some(inv)
    }

    /// What Google says back about invitations: the answer already given (here or on another
    /// device), or why an answer given here did not go through (then it is asked for anew).
    pub(super) fn invite_answers(&mut self) {
        let got: Vec<InviteNews> = self.invite_rx.as_ref().map(|(_, rx)| rx.try_iter().collect()).unwrap_or_default();
        for (uid, key, given, res) in got {
            match res {
                // (what Google had, read before an answer clicked meanwhile: the click stands)
                Ok(Some(_)) if !given && self.invite_said.contains_key(&key) => {}
                Ok(Some(answer)) => {
                    if answer == "declined" {
                        self.store.events.retain(|e| e.id != crate::gcal::invite_id(&uid, e.date));
                        self.save_now = true;
                    }
                    if given {
                        // Google's own copy of the meeting, changed, is read at once
                        self.gcal_last = -1e9;
                        self.set_status(t!("ui.settings.gcal.saved"));
                    }
                    self.invite_said.insert(key, answer);
                }
                Ok(None) => {}
                Err(e) => {
                    crate::diag::log(format!("invitation answer: {e}"));
                    if given {
                        // not shown as given; what Google has is asked for when the bar shows again
                        self.invite_said.remove(&key);
                        self.invite_asked.remove(&key);
                        self.set_status(t!("ui.settings.gcal.save_failed", e = e));
                    }
                }
            }
            self.touched = true;
        }
    }

    /// Asks Google in the background, once a run per meeting, about an invitation: with `answer`,
    /// gives that answer; without, reads the one already given. It comes back to `invite_answers`
    /// (kept under `key`, see `Invitation::key`).
    fn ask_google_invite(&mut self, uid: &str, key: &str, answer: Option<&'static str>) {
        let (acc, uid, key, ctx) = (self.store.account.clone(), uid.to_string(), key.to_string(), self.ctx.clone());
        let tx = self.invite_rx.get_or_insert_with(std::sync::mpsc::channel).0.clone();
        std::thread::spawn(move || {
            let res = match answer {
                Some(a) => crate::google::answer_invitation(&acc, &uid, a).map(|_| Some(a.to_string())),
                None => crate::google::invitation_answer(&acc, &uid),
            };
            let _ = tx.send((uid, key, answer.is_some(), res));
            ctx.request_repaint();
        });
    }

    /// The answer to an invitation as an email to its organiser, with the calendar part his
    /// calendar program reads (for accounts without Google Calendar). It goes out the way written
    /// mail does: through the Outbox (sent later when offline), then kept in Sent. False (and
    /// said in the status bar) when it could not be made.
    fn answer_by_mail(&mut self, m: &Message, inv: &crate::gcal::Invitation, file: &str, answer: &'static str) -> bool {
        if !self.queue_writable() {
            self.set_status(t!("core.outbox.failed"));
            return false;
        }
        let acc = self.account_for(m.account);
        let ics = std::fs::read_to_string(file).unwrap_or_default();
        let Some(reply) = crate::gcal::reply(&ics, &acc.email, answer, chrono::Utc::now()) else {
            self.set_status(t!("cal.invite.no_reply"));
            return false;
        };
        let reply_file = crate::model::cache_put(reply.as_bytes(), "ics");
        // (cache_put does not say when writing failed, and keeps a file a full disk cut short)
        if !std::fs::read(&reply_file).is_ok_and(|b| b == reply.as_bytes()) && std::fs::write(&reply_file, &reply).is_err() {
            self.set_status(t!("cal.invite.no_reply"));
            return false;
        }
        let name = if acc.display_name.trim().is_empty() { acc.email.trim().to_string() } else { acc.display_name.trim().to_string() };
        let (subject, body) = match answer {
            "accepted" => (t!("cal.invite.mail_accepted", title = inv.title), t!("cal.invite.said_accepted", name = name)),
            "tentative" => (t!("cal.invite.mail_tentative", title = inv.title), t!("cal.invite.said_tentative", name = name)),
            _ => (t!("cal.invite.mail_declined", title = inv.title), t!("cal.invite.said_declined", name = name)),
        };
        let id = self.store.new_id();
        let sent = Message {
            id,
            folder: Folder::Outbox,
            account: m.account,
            from_name: acc.display_name.clone(),
            from_addr: acc.email.clone(),
            to: inv.organizer.clone(),
            cc: String::new(),
            subject: subject.into_owned(),
            body: format!("{body}\n"),
            date: Local::now().naive_local(),
            read: true,
            flagged: false,
            attachments: vec!["response.ics".into()],
            sample: false,
            html_path: String::new(),
            inline: vec![],
            attachment_files: vec![reply_file.clone()],
            labels: vec![],
            uid: None,
            body_path: String::new(),
            partial: false,
            snippet: String::new(),
            on_disk: false,
            ai: false,
            ai_editable: false,
            auth: String::new(),
            wire_id: None,
            mail_id: None,
        };
        self.store.messages.push(sent);
        // remembered, so the answer still shows after a restart (the last 200)
        let key = inv.key();
        self.prefs.invite_answers.retain(|(k, _)| *k != key);
        self.prefs.invite_answers.push((key, answer.to_string()));
        let over = self.prefs.invite_answers.len().saturating_sub(200);
        self.prefs.invite_answers.drain(..over);
        self.save_now = true;
        self.touched = true;
        self.queue_delivery(id, crate::model::Delivery::Waiting(chrono::Utc::now().timestamp_millis()));
        true
    }

    /// The person's addresses for `m`'s warning: the account's, and the alias its From was made of
    /// (addy.io and the like) when a month of their own mail went to it (`phish::long_used`; worked
    /// out once, a "no" again only when the mailbox has grown).
    pub(super) fn my_addresses(&mut self, m: &Message) -> Vec<String> {
        let mut mine = vec![self.account_ref(m.account).email.clone()];
        if let Some(alias) = crate::phish::alias_of(&m.from_addr) {
            let count = self.store.messages.len();
            let known = match self.own_aliases.get(&alias) {
                Some(&(at, yes)) if yes || at == count => yes,
                _ => {
                    // other received mail to that very address (not spam, not the bin)
                    let sent_to = |x: &&Message| {
                        x.id != m.id && !matches!(x.folder, Folder::Sent | Folder::Outbox | Folder::Drafts | Folder::Junk | Folder::Trash) && (crate::phish::addressed_to(&x.to, &alias) || crate::phish::addressed_to(&x.cc, &alias))
                    };
                    let yes = crate::phish::long_used(self.store.messages.iter().filter(sent_to).map(|m| m.date));
                    self.own_aliases.insert(alias.clone(), (count, yes));
                    yes
                }
            };
            if known {
                mine.push(alias);
            }
        }
        mine
    }

    /// The warning over an email that may not be from who it says (`crate::phish`): what the app
    /// found itself, the AI check on its way or done, and a way to ask for one. What the app
    /// found stays shown whatever the model says.
    pub(super) fn phish_banner(&mut self, ui: &mut Ui, m: &Message) {
        if matches!(m.folder, Folder::Sent | Folder::Outbox | Folder::Drafts) {
            return;
        }
        let mine = self.my_addresses(m);
        let mine: Vec<&str> = mine.iter().map(String::as_str).collect();
        let check = self.phish_checks.get(&m.id);
        // (a .eml file's own Authentication-Results were not written by our server)
        let auth = if m.id >= FILE_IDS { "" } else { check.map(|c| c.auth.as_str()).filter(|a| !a.is_empty()).unwrap_or(&m.auth) };
        let found = crate::phish::signals(m, auth, &mine);
        let weak = crate::phish::weak_signals(self.links_elsewhere.get(&m.id).map(Vec::as_slice).unwrap_or(&[]), check.is_some_and(|c| c.injected));
        let busy = self.phish_checking.contains_key(&m.id);
        if found.is_empty() && weak.is_empty() && check.is_none() && !busy {
            return;
        }
        use crate::phish::Level;
        let level = check.and_then(|c| c.verdict.as_ref().ok()).map(|v| v.level);
        let danger = !found.is_empty() || level == Some(Level::Phishing);
        let (tone, title) = if danger {
            (FLAG, t!("mail.phish.title_danger"))
        } else if level == Some(Level::Suspicious) || !weak.is_empty() {
            (WARN(), t!("mail.phish.title_suspicious"))
        } else {
            (MUTED(), if busy { t!("mail.phish.checking") } else { t!("mail.phish.title_checked") })
        };
        let mut ask = false;
        Frame::new()
            .fill(if tone == MUTED() { SURFACE() } else { tone.gamma_multiply(0.12) })
            .stroke(Stroke::new(1.0, tone.gamma_multiply(0.6)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 8))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(RichText::new(format!("{}  {title}", ic::WARNING)).font(semibold(13.5)).color(if tone == MUTED() { TEXT() } else { tone }));
                // (all of it plain text: nothing from the email or the model is a link here)
                for f in found.iter().chain(&weak) {
                    ui.label(RichText::new(format!("•  {f}")).size(13.0).color(TEXT()));
                }
                // (no spinner and no timer: the check's thread wakes the window when it is done)
                if busy && tone != MUTED() {
                    ui.label(RichText::new(t!("mail.phish.checking")).size(13.0).color(MUTED()));
                }
                match check.map(|c| &c.verdict) {
                    Some(Ok(v)) => {
                        let said = match v.level {
                            Level::Phishing => t!("mail.phish.ai_phishing"),
                            Level::Suspicious => t!("mail.phish.ai_suspicious"),
                            Level::NoSigns => t!("mail.phish.ai_no_signs"),
                        };
                        ui.label(RichText::new(said).size(13.0).font(semibold(13.0)).color(TEXT()));
                        for r in &v.reasons {
                            ui.label(RichText::new(format!("•  {r}")).size(13.0).color(TEXT()));
                        }
                    }
                    // (an earlier failure is not shown while it is being tried again)
                    Some(Err(e)) if !busy => {
                        ui.label(RichText::new(t!("mail.phish.failed", error = e)).size(13.0).color(MUTED()));
                    }
                    _ => {}
                }
                if danger {
                    ui.label(RichText::new(t!("mail.phish.advice")).size(12.5).color(MUTED()));
                }
                if !busy && check.is_none_or(|c| c.verdict.is_err()) {
                    ask = ui.link(RichText::new(t!("mail.phish.ask_ai")).size(13.0)).clicked();
                }
            });
        if ask {
            self.actions.push(Action::CheckPhishing(m.id));
        }
        ui.add_space(6.0);
    }

    /// A one-time code in the email (`crate::otp`), above the text, with a button that copies it.
    /// The button then says it was copied, for that message (no timer to repaint).
    pub(super) fn code_bar(&mut self, ui: &mut Ui, m: &Message) {
        // (not from the subject alone while the text is still on its way)
        if matches!(m.folder, Folder::Sent | Folder::Outbox | Folder::Drafts) || m.body.is_empty() {
            return;
        }
        // A reply or forward ("[EXTERNAL] Re: …" too): any code in it is the earlier email's.
        let s = m.subject.trim_start();
        let s = s.strip_prefix('[').and_then(|r| r.split_once(']')).map_or(s, |(_, r)| r);
        if thread_subject(s) != s.to_lowercase().split_whitespace().collect::<Vec<_>>().join(" ") {
            return;
        }
        let Some(code) = crate::otp::find(&m.subject, &m.body) else { return };
        let done_key = id(("code_copied", m.id));
        let done = ui.data(|d| d.get_temp::<bool>(done_key).unwrap_or(false));
        let mut copy = false;
        Frame::new()
            .fill(SURFACE())
            .stroke(Stroke::new(1.0, BORDER()))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(12, 6))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.horizontal(|ui| {
                    ui.label(RichText::new(t!("mail.reading.code")).size(13.0).color(MUTED()));
                    let shown = ui.add(egui::Label::new(RichText::new(&code).font(semibold(18.0)).color(TEXT())).sense(Sense::click()));
                    copy = shown.on_hover_cursor(egui::CursorIcon::PointingHand).on_hover_text(t!("mail.reading.code_copy")).clicked();
                    let label = if done { format!("{}  {}", ic::CHECK, t!("mail.reading.code_copied")) } else { t!("mail.reading.code_copy").to_string() };
                    copy |= ui.button(label).clicked();
                });
            });
        if copy {
            ui.ctx().copy_text(code);
            ui.data_mut(|d| d.insert_temp(done_key, true));
        }
        ui.add_space(6.0);
    }

    /// An email inviting to a meeting (it carries a calendar file): what and when, above the
    /// text, what else is in the calendar then, and the answer, written to the meeting in Google
    /// Calendar (Google tells the organiser); the answer already given is read from there.
    pub(super) fn invitation_bar(&mut self, ui: &mut Ui, m: &Message) {
        if self.preview.is_some() { return; }
        let Some(file) = m.attachment_files.iter().find(|f| f.ends_with(".ics")) else { return };
        let Some(inv) = self.invitation_to_calendar(file) else { return };
        let key = inv.key();
        let test = self.shot.is_some() && std::env::var("POCZTA_START").as_deref() == Ok("invite");
        // (one day of a repeating meeting: Google would answer for the whole series, so it is
        // answered by email, which names that day)
        let google = m.account == 0 && self.google_calendar() && !inv.instance();
        // without Google Calendar: an email to the organiser (not to oneself)
        let by_mail = !google && !inv.organizer.is_empty() && !inv.organizer.eq_ignore_ascii_case(self.account_ref(m.account).email.trim());
        // (an older word about a meeting than the calendar has is only shown)
        let can_answer = inv.asks && !inv.cancelled && !inv.stale
            && invitation_actions_enabled(std::env::var_os("POCZTA_OFFLINE").is_some(), test, google || by_mail);
        if can_answer && google && !test && self.invite_asked.insert(key.clone()) {
            self.ask_google_invite(&inv.uid, &key, None);
        }
        let end = inv.start + chrono::Duration::minutes(inv.minutes);
        let when = if inv.all_day {
            format!("{}, {}", i18n::date(inv.start.date()), t!("cal.invite.all_day"))
        } else {
            format!("{} {}–{}", i18n::date(inv.start.date()), inv.start.format("%H:%M"), end.format("%H:%M"))
        };
        // (a pass over the events in memory, only while an invitation is shown)
        let clash = if inv.cancelled { Vec::new() } else { crate::gcal::clashes(&self.store.events, &inv).into_iter().map(|e| e.title.clone()).collect() };
        ui.add_space(10.0);
        Frame::new().fill(HOVER()).stroke(Stroke::new(1.0, BORDER())).corner_radius(CornerRadius::same(6)).inner_margin(Margin::symmetric(12, 8)).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                ui.label(RichText::new(ic::CALENDAR).size(16.0).color(ACCENT()));
                ui.label(RichText::new(&inv.title).size(14.5).strong().color(TEXT()));
                if inv.cancelled {
                    ui.label(RichText::new(t!("cal.invite.cancelled")).size(13.5).color(FLAG));
                }
                ui.label(RichText::new(when).size(13.5).color(TEXT()));
                if !inv.zone.is_empty() && !inv.all_day {
                    ui.label(RichText::new(t!("cal.invite.zone", zone = inv.zone)).size(12.5).color(MUTED()));
                }
                if !inv.location.is_empty() {
                    ui.label(RichText::new(&inv.location).size(13.5).color(MUTED()));
                }
            });
            if let Some(first) = clash.first() {
                let text = if clash.len() == 1 { t!("cal.invite.clash", title = first) } else { t!("cal.invite.clash_more", title = first, n = clash.len() - 1) };
                ui.label(RichText::new(text).size(13.0).color(FLAG));
            }
            if can_answer {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let said = self.invite_said.get(&key).cloned();
                    for (answer, label) in [("accepted", t!("cal.invite.accept")), ("tentative", t!("cal.invite.maybe")), ("declined", t!("cal.invite.decline"))] {
                        let on = said.as_deref() == Some(answer);
                        let b = ui.add(egui::Button::new(RichText::new(label).size(13.5)).selected(on));
                        // (who the answer goes to, when it goes as an email)
                        let b = if by_mail { b.on_hover_text(t!("cal.invite.goes_to", who = inv.organizer)) } else { b };
                        if b.clicked() && !on && !test {
                            let sent = if google {
                                self.ask_google_invite(&inv.uid, &key, Some(answer));
                                true
                            } else {
                                self.answer_by_mail(m, &inv, file, answer)
                            };
                            if !sent {
                                continue;
                            }
                            self.invite_said.insert(key.clone(), answer.to_string());
                            // (one day of a series: the series in the calendar stays as it is)
                            let series = !inv.instance();
                            if series && answer == "declined" {
                                // (Google's own copy goes at the next reading: declined meetings are not read)
                                self.store.events.retain(|e| e.id != crate::gcal::invite_id(&inv.uid, e.date));
                                self.save_now = true;
                                self.touched = true;
                            } else if series && said.as_deref() == Some("declined") {
                                // declined before: the meeting back into the calendar
                                self.invites.remove(file.as_str());
                                self.invitation_to_calendar(file);
                            }
                        }
                    }
                });
            }
        });
    }

    /// A link of an email: web addresses in the web browser, e-mail addresses in a new message.
    pub(super) fn open_link(&mut self, href: &str) {
        if std::env::var_os("POCZTA_OFFLINE").is_some() { return; }
        let h = href.trim();
        if let Some(addr) = h.strip_prefix("mailto:") {
            let to = addr.split('?').next().unwrap_or("").to_string();
            self.compose_account = self.view_account;
            self.open_composer(to, String::new(), String::new(), String::new(), None, None);
        } else if h.starts_with("http://") || h.starts_with("https://") {
            crate::oauth::open_url(h);
        }
    }

    /// The formatted email in `rect`: drawn on the drawing thread at this width, shown as a
    /// picture that scrolls; links open on a click.
    pub(super) fn email_view(&mut self, ui: &mut Ui, m: &Message, rect: Rect) {
        if self.email_engine.is_none() {
            self.email_engine = Some(crate::htmlview::Engine::start(self.ctx.clone()));
        }
        self.poll_email();
        let ppp = ui.ctx().pixels_per_point();
        let width = (rect.width() - 14.0).max(120.0);
        let key = crate::htmlview::key_of(m.id, &m.html_path, width, ppp);
        if self.email_asked.0 != key {
            match crate::htmlview::prepare(&m.html_path, &m.inline) {
                Some(html) => {
                    if let Some(e) = &self.email_engine {
                        e.show(crate::htmlview::Wanted { key, html, width, scale: ppp });
                    }
                }
                None => {
                    crate::prof::reader_content_error(m.id, &self.ctx);
                    crate::diag::log("email view: its formatted text can't be read");
                }
            }
            self.email_asked = (key, m.id);
        }
        let pic_key = self.email_pic.as_ref().filter(|p| p.id == m.id).map(|p| p.key);
        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
            egui::ScrollArea::vertical().id_salt(("email", m.id)).auto_shrink([false, false]).show(ui, |ui| {
                let Some(pic) = self.email_pic.as_ref().filter(|p| p.id == m.id) else {
                    ui.add_space(30.0);
                    ui.horizontal(|ui| {
                        ui.add_space(20.0);
                        ui.add(egui::Spinner::new().size(14.0).color(ACCENT()));
                        ui.label(RichText::new(t!("mail.reading.loading")).color(MUTED()));
                    });
                    return;
                };
                let mut top_left = None;
                let mut hovered = None;
                let mut clicked = None;
                ui.spacing_mut().item_spacing.y = 0.0;
                for (tex, size) in &pic.strips {
                    let (r, resp) = ui.allocate_exact_size(*size, Sense::click());
                    let origin = *top_left.get_or_insert(r.min);
                    match tex {
                        Some(tex) => {
                            if ui.is_rect_visible(r) {
                                self.read_painted = Some(m.id);
                            }
                            ui.painter().image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        }
                        // (this part is a moment away)
                        None => {
                            ui.painter().rect_filled(r, CornerRadius::ZERO, Color32::WHITE);
                        }
                    }
                    if let Some(p) = resp.hover_pos() {
                        hovered = Some(p - origin);
                    }
                    if resp.clicked() {
                        clicked = resp.interact_pointer_pos().map(|p| p - origin);
                    }
                    resp.context_menu(|ui| {
                        if ui.button(t!("mail.reading.copy_text")).clicked() {
                            ui.ctx().copy_text(m.body.clone());
                            ui.close();
                        }
                        if let Some(h) = self.email_hover.1.clone().filter(|_| self.email_hover.0 == pic.key) {
                            if ui.button(t!("mail.reading.copy_link")).clicked() {
                                ui.ctx().copy_text(h);
                                ui.close();
                            }
                        }
                    });
                }
                if let Some(key) = pic_key {
                    let now = self.clock();
                    if let (Some(e), Some(v)) = (&self.email_engine, clicked) {
                        e.link_at(key, v.x, v.y, true);
                    }
                    if let (Some(e), Some(v)) = (&self.email_engine, hovered) {
                        // which link is under the pointer: asked now and then while it moves
                        if ui.ctx().input(|i| i.pointer.is_moving()) && now - self.email_hover.2 > 0.08 {
                            self.email_hover.2 = now;
                            e.link_at(key, v.x, v.y, false);
                        }
                        if self.email_hover.0 == key {
                            if let Some(h) = &self.email_hover.1 {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                                // where the link goes, in the corner (like a browser)
                                let txt = h.chars().take(90).collect::<String>();
                                let r = ui.clip_rect();
                                let g = ui.painter().layout_no_wrap(txt, FontId::proportional(12.0), TEXT2());
                                let bg = Rect::from_min_size(Pos2::new(r.left() + 4.0, r.bottom() - g.size().y - 10.0), g.size() + Vec2::new(12.0, 6.0));
                                ui.painter().rect_filled(bg, CornerRadius::same(4), SURFACE());
                                ui.painter().galley(bg.min + Vec2::new(6.0, 3.0), g, TEXT2());
                            }
                        }
                    }
                }
                if !pic.done {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                }
            });
        });
    }

    // ------------------------------------------------------------ windows

    /// Email files (.eml) handed over by a start from Explorer (see open_file), each in a reading
    /// window. They are read in the background (a big file, or one on a network drive, would
    /// hold every window) and come back through `files`.
    pub(super) fn open_files(&mut self) {
        // (a copy closing for an update leaves them to the new one)
        if self.quitting {
            return;
        }
        let files = crate::open_file::take();
        if files.is_empty() {
            return;
        }
        // (counted until opened: an update waits for them, see `install_update`)
        self.files_pending += files.len();
        self.files_show = true;
        let (tx, ctx) = (self.files.0.clone(), self.ctx.clone());
        std::thread::spawn(move || {
            for path in files {
                let name = std::path::Path::new(&path).file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                // (an email file is a few MB; a huge one is not read whole into the app's memory;
                // a crash in the parser comes back as "unreadable", or the count would never drop)
                let read = || -> Option<Message> {
                    use std::io::Read;
                    let mut raw = vec![];
                    std::fs::File::open(&path).ok()?.take((200 << 20) + 1).read_to_end(&mut raw).ok()?;
                    (raw.len() <= 200 << 20).then(|| crate::net::parse(&raw, true, false)).flatten()
                };
                let _ = tx.send(std::panic::catch_unwind(std::panic::AssertUnwindSafe(read)).ok().flatten().ok_or(name));
                ctx.request_repaint();
            }
        });
    }

    /// The .eml files read meanwhile, each opened in a reading window. The message is not in the
    /// mailbox: its id is from the top of the range, where `msg` finds it among the open windows
    /// (for reply, forward and its attachments).
    pub(super) fn files_read(&mut self) {
        if self.files_pending == 0 {
            return;
        }
        // A reading window is made only while the main window is drawn (minimized or in the tray
        // it isn't), and one made before the main window comes to the front would end up under
        // it: the main window comes back first, then the message opens over it. (The accounts
        // are known once the mailbox is read: the reply's account is chosen from them.)
        let minimized = self.ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        if self.files_show && (self.hidden || minimized) && !self.focus_pending {
            self.files_show = false;
            let ctx = self.ctx.clone();
            self.show_window(&ctx);
        }
        // (on the first frame the main window is not on screen yet)
        if self.drawn == 0 || self.loading.is_some() || self.hidden || minimized || self.focus_pending {
            return;
        }
        while let Ok(read) = self.files.1.try_recv() {
            self.files_pending = self.files_pending.saturating_sub(1);
            match read {
                Ok(mut m) => {
                    let key = self.next_key;
                    self.next_key += 1;
                    m.id = FILE_IDS + key;
                    // (answered from the account it came to, when it is one of them)
                    let to: Vec<String> = people_in(&m.to).into_iter().chain(people_in(&m.cc)).map(|(_, a)| a.to_lowercase()).collect();
                    if let Some(a) = (0..=self.store.extra.len() as u32).find(|&a| to.contains(&self.account_ref(a).email.to_lowercase())) {
                        m.account = a;
                    }
                    self.readers.push(ReaderWin { key, msg: m, web: None, failed: false, tries: 0, last: None });
                    crate::diag::log("email files: a .eml file opened in a reading window");
                }
                Err(name) => {
                    crate::diag::log("email files: a .eml file could not be read");
                    self.set_status(t!("core.open_file.unreadable", name = name));
                }
            }
        }
    }

    /// Messages opened in windows of their own: frameless, movable and resizable, with the
    /// formatted text, the attachments and reply / forward / AI link.
    pub(super) fn readers_ui(&mut self, ctx: &egui::Context) {
        if self.readers.is_empty() {
            return;
        }
        let mut readers = std::mem::take(&mut self.readers);
        let main_pos = ctx.input(|inp| inp.viewport().outer_rect).map(|r| r.min);
        let mut closed: Vec<u64> = vec![];
        for (i, r) in readers.iter_mut().enumerate() {
            let m = r.msg.clone();
            let title = if m.subject.trim().is_empty() { t!("mail.reading.no_subject").into_owned() } else { m.subject.clone() };
            let mut builder = egui::ViewportBuilder::default()
                .with_title(format!("{title}{}", reader_marker(r.key)))
                .with_inner_size([860.0, 720.0])
                .with_min_inner_size([420.0, 300.0])
                .with_decorations(false)
                .with_active(!crate::unseen())
                .with_taskbar(!crate::unseen())
                .with_icon(self.icon.clone());
            if let Some(main) = main_pos {
                builder = builder.with_position(main + Vec2::new(260.0 + 30.0 * i as f32, 40.0 + 30.0 * i as f32));
            }
            let mut open = true;
            ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(("reader", r.key)), builder, |root, _class| {
                if root.ctx().input(|inp| inp.viewport().close_requested()) {
                    open = false;
                }
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG()).inner_margin(Margin { left: 18, right: 8, top: 8, bottom: 10 }))
                    .show(root, |ui| {
                        // line 1: the subject (drag to move, double click to maximize) and the window buttons
                        let bar = Rect::from_min_size(ui.max_rect().min - Vec2::new(18.0, 8.0), Vec2::new(ui.max_rect().width() + 26.0, 48.0));
                        let drag = ui.interact(bar, id(("reader-bar", r.key)), Sense::click_and_drag());
                        if drag.double_clicked() {
                            let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                        } else if drag.drag_started_by(egui::PointerButton::Primary) {
                            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                        }
                        ui.horizontal(|ui| {
                            let w = ui.available_width() - 130.0;
                            // (a right click copies it; a left one stays the bar's, to move the window)
                            let (tr, title_resp) = ui.allocate_exact_size(Vec2::new(w.max(50.0), 34.0), Sense::click());
                            line_f(ui.painter(), Pos2::new(tr.left(), tr.top() + 5.0), &title, semibold(18.0), TEXT(), tr.width());
                            if title_resp.double_clicked() {
                                let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                            }
                            if !m.subject.trim().is_empty() {
                                copy_menu(&title_resp, || vec![(t!("mail.reading.copy_subject").into_owned(), m.subject.clone())]);
                            }
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                ui.spacing_mut().item_spacing.x = 0.0;
                                let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                                if window_button(ui, WinButton::Close).on_hover_text(t!("mail.reading.close")).clicked() {
                                    open = false;
                                }
                                let kind = if maxed { WinButton::Restore } else { WinButton::Maximize };
                                if window_button(ui, kind).clicked() {
                                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                                }
                                if window_button(ui, WinButton::Minimize).on_hover_text(t!("mail.reading.minimize")).clicked() {
                                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                                }
                            });
                        });
                        ui.add_space(6.0);
                        // line 2: the sender, the time, and what can be done with the message
                        let (sr, _) = ui.allocate_exact_size(Vec2::new(ui.available_width() - 10.0, 50.0), Sense::hover());
                        self.avatar_or_logo(ui, Pos2::new(sr.left() + 22.0, sr.center().y), 22.0, &m.from_name, &m.from_addr);
                        let who = if m.from_name.is_empty() { m.from_addr.clone() } else { format!("{} <{}>", m.from_name, m.from_addr) };
                        let when = format!("{} {}", i18n::date(m.date.date()), m.date.format("%H:%M"));
                        let p = ui.painter();
                        let who_w = line_f(p, Pos2::new(sr.left() + 56.0, sr.top() + 4.0), &who, semibold(14.5), ACCENT(), sr.width() - 330.0);
                        let first = people_in(&m.to).into_iter().next();
                        let first_name = first.as_ref().map(|x| x.0.clone()).unwrap_or_else(|| "—".into());
                        let to_w = line(p, Pos2::new(sr.left() + 56.0, sr.top() + 26.0), &t!("mail.reading.to_name", name = first_name), 13.0, MUTED(), sr.width() - 330.0);
                        p.text(Pos2::new(sr.right(), sr.top() + 4.0), Align2::RIGHT_TOP, &when, FontId::proportional(13.5), TEXT());
                        if !m.from_addr.trim().is_empty() {
                            let from_r = ui.interact(Rect::from_min_size(Pos2::new(sr.left() + 56.0, sr.top() + 2.0), Vec2::new(who_w, 22.0)), id(("reader-from", r.key)), Sense::click());
                            copy_spot(ui, &from_r, &who, || person_copies(&m.from_name, &m.from_addr));
                        }
                        if let Some((n, a)) = first.as_ref().filter(|(_, a)| !a.trim().is_empty()) {
                            let to_r = ui.interact(Rect::from_min_size(Pos2::new(sr.left() + 56.0, sr.top() + 24.0), Vec2::new(to_w, 20.0)), id(("reader-to", r.key)), Sense::click());
                            copy_spot(ui, &to_r, a, || person_copies(n, a));
                        }
                        let mut x = sr.right() - 12.0;
                        let acts = [
                            (ic::LINK, t!("mail.reading.copy_for_ai")),
                            (ic::FORWARD, t!("mail.reading.forward")),
                            (ic::REPLY_ALL, t!("mail.reading.reply_all")),
                            (ic::REPLY, t!("mail.reading.reply")),
                        ];
                        for (k, (icon, tip)) in acts.iter().enumerate() {
                            // (a message from a file has no lasting id for an AI link to come back to)
                            if k == 0 && m.id >= FILE_IDS {
                                continue;
                            }
                            let rr = Rect::from_center_size(Pos2::new(x, sr.top() + 36.0), Vec2::splat(26.0));
                            let resp = ui.interact(rr, id(("reader-act", r.key, k)), Sense::click());
                            if resp.hovered() {
                                ui.painter().rect_filled(rr, CornerRadius::same(4), HOVER());
                            }
                            paint_icon(ui.painter(), rr.center(), icon, 16.0, MUTED());
                            hint_above(ui, &resp, tip);
                            if resp.clicked() {
                                self.actions.push(match k {
                                    0 => Action::CopyForAi(m.id),
                                    1 => Action::Forward(m.id),
                                    2 => Action::Reply(m.id, true),
                                    _ => Action::Reply(m.id, false),
                                });
                            }
                            x -= 30.0;
                        }
                        recipients_row(ui, m.id, &m.to, &m.cc, 56.0, false);
                        // attachments
                        if !m.attachments.is_empty() {
                            ui.horizontal_wrapped(|ui| {
                                ui.spacing_mut().item_spacing = Vec2::new(6.0, 6.0);
                                for (k, a) in m.attachments.iter().enumerate() {
                                    let open_it = ui.add(egui::Button::new(RichText::new(format!("📎 {a}")).color(TEXT())).stroke(Stroke::new(1.0, BORDER())));
                                    hint_above(ui, &open_it, &t!("mail.reading.open"));
                                    if open_it.clicked() {
                                        self.actions.push(Action::OpenAttachment(m.id, k));
                                    }
                                    let save = ui.add(egui::Button::new(RichText::new(ic::DOWNLOAD).color(ACCENT())).frame(false));
                                    hint_above(ui, &save, &t!("mail.reading.save_downloads"));
                                    if save.clicked() {
                                        self.actions.push(Action::SaveAttachment(m.id, k));
                                    }
                                }
                            });
                        }
                        self.phish_banner(ui, &m);
                        self.code_bar(ui, &m);
                        self.invitation_bar(ui, &m);
                        ui.add_space(6.0);
                        // the text: formatted (Edge engine) when there is a formatted version
                        let avail = ui.available_rect_before_wrap();
                        let rect = Rect::from_min_max(avail.min, Pos2::new(avail.right() - 10.0, avail.bottom() - 4.0));
                        let formatted = !m.html_path.is_empty() && !self.mail_view.failed && !r.failed && !ui.ctx().embed_viewports();
                        if formatted {
                            ui.allocate_rect(rect, Sense::hover());
                            ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(6), Stroke::new(1.0, BORDER()), egui::StrokeKind::Outside);
                            match &r.web {
                                None => {
                                    r.tries += 1;
                                    if let Some(hwnd) = crate::compose_view::find_window(&reader_marker(r.key)) {
                                        match crate::webview::standalone(hwnd, &m, rect) {
                                            Ok(v) => {
                                                crate::diag::log("reading window: formatted view shown");
                                                r.web = Some(v);
                                                r.last = Some(rect);
                                            }
                                            Err(e) => {
                                                crate::diag::log(format!("reading window: formatted view not available ({e})"));
                                                r.failed = true;
                                            }
                                        }
                                    } else if r.tries > 120 {
                                        r.failed = true;
                                    } else {
                                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
                                    }
                                }
                                Some((v, _)) => {
                                    // a menu open over the email (copying an address): the view,
                                    // always on top of the drawing, steps aside from it
                                    let rect = if ui.ctx().any_popup_open() {
                                        ui.ctx().memory(|mem| {
                                            mem.areas()
                                                .visible_layer_ids()
                                                .into_iter()
                                                .filter(|l| l.order == egui::Order::Foreground)
                                                .filter_map(|l| mem.area_rect(l.id))
                                                .fold(rect, |area, p| beside(area, p.expand(4.0)))
                                        })
                                    } else {
                                        rect
                                    };
                                    // (no room beside the menu: a point, never an endless rect)
                                    let rect = if rect.is_positive() { rect } else { Rect::from_min_size(avail.min, Vec2::splat(1.0)) };
                                    if r.last != Some(rect) {
                                        crate::webview::place(v, rect);
                                        r.last = Some(rect);
                                    }
                                }
                            }
                        } else {
                            let blocks = self.card_blocks(&m);
                            egui::ScrollArea::vertical().id_salt(("reader-body", r.key)).auto_shrink([false, false]).show(ui, |ui| {
                                Frame::new().stroke(Stroke::new(1.0, BORDER())).corner_radius(CornerRadius::same(6)).inner_margin(Margin::symmetric(24, 20)).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    match &blocks {
                                        Some(b) if !b.is_empty() => self.render_html(ui, &m, b),
                                        _ => {
                                            ui.add(egui::Label::new(RichText::new(&m.body).size(14.5).color(TEXT())).selectable(true).wrap());
                                        }
                                    }
                                });
                            });
                        }
                    });
                if !root.ctx().embed_viewports() {
                    window_edges(root);
                }
            });
            if !open {
                closed.push(r.key);
            }
        }
        readers.retain(|r| !closed.contains(&r.key));
        // (windows opened meanwhile come after the ones drawn)
        readers.append(&mut self.readers);
        self.readers = readers;
    }

    /// Attachment windows: the file shown by the Edge engine (PDF with its own viewer), with
    /// "Zapisz w Pobranych" and "Otwórz w programie".
    pub(super) fn previews_ui(&mut self, ctx: &egui::Context) {
        let mut previews = std::mem::take(&mut self.previews);
        let main_pos = ctx.input(|inp| inp.viewport().outer_rect).map(|r| r.min);
        let mut closed: Vec<u64> = vec![];
        for (i, p) in previews.iter_mut().enumerate() {
            let mut builder = egui::ViewportBuilder::default()
                .with_title(format!("{}{}", p.name, preview_marker(p.key)))
                .with_inner_size([980.0, 760.0])
                .with_min_inner_size([420.0, 300.0])
                .with_decorations(false)
                .with_active(!crate::unseen())
                .with_taskbar(!crate::unseen())
                .with_icon(self.icon.clone());
            if let Some(main) = main_pos {
                builder = builder.with_position(main + Vec2::new(220.0 + 30.0 * i as f32, 30.0 + 30.0 * i as f32));
            }
            let mut open = true;
            let (mut save, mut outside) = (false, false);
            ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(("preview", p.key)), builder, |root, _class| {
                if root.ctx().input(|inp| inp.viewport().close_requested()) {
                    open = false;
                }
                egui::CentralPanel::default().frame(Frame::new().fill(BG()).inner_margin(Margin { left: 14, right: 6, top: 6, bottom: 8 })).show(root, |ui| {
                    // the top line: the file's name (drag to move), what to do with it, window buttons
                    let bar = Rect::from_min_size(ui.max_rect().min - Vec2::new(14.0, 6.0), Vec2::new(ui.max_rect().width() + 20.0, 46.0));
                    let drag = ui.interact(bar, id(("preview-bar", p.key)), Sense::click_and_drag());
                    if drag.double_clicked() {
                        let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                    } else if drag.drag_started_by(egui::PointerButton::Primary) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(format!("📎 {}", p.name)).font(semibold(15.0)).color(TEXT()));
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                            if window_button(ui, WinButton::Close).on_hover_text(t!("mail.reading.close")).clicked() {
                                open = false;
                            }
                            let kind = if maxed { WinButton::Restore } else { WinButton::Maximize };
                            if window_button(ui, kind).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                            }
                            if window_button(ui, WinButton::Minimize).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                            }
                            ui.add_space(12.0);
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if ui.button(t!("mail.reading.open_in_app")).on_hover_text(t!("mail.reading.open_in_app_tip")).clicked() {
                                outside = true;
                            }
                            if ui.add(egui::Button::new(RichText::new(t!("mail.reading.save_to_downloads")).color(Color32::WHITE)).fill(ACCENT())).clicked() {
                                save = true;
                            }
                        });
                    });
                    ui.add_space(6.0);
                    let avail = ui.available_rect_before_wrap();
                    let rect = Rect::from_min_max(avail.min, Pos2::new(avail.right() - 8.0, avail.bottom() - 2.0));
                    ui.allocate_rect(rect, Sense::hover());
                    ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(6), Stroke::new(1.0, BORDER()), egui::StrokeKind::Outside);
                    if p.failed {
                        ui.put(rect, egui::Label::new(RichText::new(t!("mail.reading.preview_unavailable")).color(MUTED())));
                        return;
                    }
                    match &p.web {
                        None => {
                            p.tries += 1;
                            if let Some(hwnd) = crate::compose_view::find_window(&preview_marker(p.key)) {
                                match crate::webview::file_view(hwnd, &p.path, rect) {
                                    Ok(v) => {
                                        p.web = Some(v);
                                        p.last = Some(rect);
                                    }
                                    Err(e) => {
                                        crate::diag::log(format!("attachment preview: not available ({e})"));
                                        p.failed = true;
                                    }
                                }
                            } else if p.tries > 120 {
                                p.failed = true;
                            } else {
                                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
                            }
                        }
                        Some((v, _)) => {
                            if p.last != Some(rect) {
                                crate::webview::place(v, rect);
                                p.last = Some(rect);
                            }
                        }
                    }
                });
                if !root.ctx().embed_viewports() {
                    window_edges(root);
                }
            });
            if save {
                self.actions.push(Action::SaveAttachment(p.msg, p.index));
            }
            if outside {
                open_with_windows(std::path::Path::new(&p.path));
            }
            if !open {
                closed.push(p.key);
            }
        }
        previews.retain(|p| !closed.contains(&p.key));
        previews.append(&mut self.previews);
        self.previews = previews;
    }
}

/// An attachment's name with its size, shortened in the middle (keeping the extension) to fit.
pub(super) fn fit_name(ui: &Ui, name: &str, size: &str, font: &FontId, room: f32) -> String {
    let make = |n: &str| if size.is_empty() { format!("📎 {n}") } else { format!("📎 {n}  ·  {size}") };
    let full = make(name);
    if text_width(ui, &full, font.clone()) <= room {
        return full;
    }
    let chars: Vec<char> = name.chars().collect();
    let ext = name.rfind('.').map(|i| name[i..].chars().count()).filter(|n| *n <= 6).unwrap_or(0);
    let mut keep = chars.len();
    while keep > 4 {
        keep -= 1;
        let head = (keep.saturating_sub(ext)).max(1);
        let short: String = chars[..head.min(chars.len())].iter().collect::<String>() + "…" + &chars[chars.len() - ext..].iter().collect::<String>();
        let t = make(&short);
        if text_width(ui, &t, font.clone()) <= room {
            return t;
        }
    }
    make(&format!("{}…", chars.iter().take(4).collect::<String>()))
}

/// A formatted email drawn by the app: strips of picture (texture, size in points), for one
/// message at one width.
pub(super) struct EmailPic {
    pub(super) key: u64,
    pub(super) id: u64,
    /// the strips drawn so far (None: still coming), each with its size in points
    pub(super) strips: Vec<(Option<egui::TextureHandle>, Vec2)>,
    pub(super) done: bool,
}

/// As many of the first three names as fit in `room` (at least one), and "+N" for the others.
pub(super) fn fit_names(ui: &Ui, prefix: &str, people: &[(String, String)], room: f32) -> String {
    let font = FontId::proportional(13.5);
    for n in (1..=people.len().clamp(1, 3)).rev() {
        let s = format!("{prefix}{}", short_names(people, n));
        if text_width(ui, &s, font.clone()) <= room || n == 1 {
            return s;
        }
    }
    format!("{prefix}—")
}

/// "Anna Kowalska, Piotr Nowak, Ewa Lis +2": the first `n` names, and how many more.
pub(super) fn short_names(people: &[(String, String)], n: usize) -> String {
    if people.is_empty() {
        return "—".to_string();
    }
    let mut out = people.iter().take(n).map(|p| p.0.clone()).collect::<Vec<_>>().join(", ");
    if people.len() > n {
        out.push_str(&format!("  +{}", people.len() - n));
    }
    out
}

pub(super) use crate::model::people_in;

pub(super) fn retained_read_timer(timer: Option<(u64, f64, bool)>, selected: Option<u64>) -> Option<(u64, f64, bool)> {
    timer.filter(|&(id, _, done)| done && Some(id) == selected)
}

#[test]
fn hiding_a_message_preserves_a_read_override_until_selection_changes() {
    let override_ = Some((1, 0.0, true));
    assert_eq!(retained_read_timer(override_, Some(1)), override_);
    assert_eq!(retained_read_timer(override_, Some(2)), None);
    assert_eq!(retained_read_timer(Some((1, 0.0, false)), Some(1)), None);
}

/// Under the sender: "Do:" and "DW:" with the first three people of each; the rest come out
/// with "+N więcej" (and go back with "Zwiń"). Nothing when it went to one person only.
pub(super) fn recipients_row(ui: &mut Ui, msg: u64, to: &str, cc: &str, indent: f32, everyone: bool) {
    const FIRST: usize = 3;
    let (to, cc) = (people_in(to), people_in(cc));
    if !everyone && to.len() <= 1 && cc.is_empty() {
        return;
    }
    let key = egui::Id::new(("rcpt-open", msg));
    let open = ui.data(|d| d.get_temp::<bool>(key)).unwrap_or(false);
    let hidden = if open { 0 } else { to.len().saturating_sub(FIRST) + cc.len().saturating_sub(FIRST) };
    let mut toggle = false;
    ui.add_space(2.0);
    ui.horizontal_top(|ui| {
    ui.add_space(indent);
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(0.0, 3.0);
        let size = 12.5;
        for (k, (label, list)) in [(t!("mail.reading.to_label"), &to), (t!("mail.reading.cc_label"), &cc)].into_iter().enumerate() {
            if list.is_empty() {
                continue;
            }
            if k == 1 && !to.is_empty() {
                ui.add_space(14.0);
            }
            ui.label(RichText::new(label).size(size).color(MUTED()));
            let shown = if open { list.len() } else { list.len().min(FIRST) };
            for (k, (name, addr)) in list.iter().take(shown).enumerate() {
                let text = if k + 1 < shown { format!("{name}, ") } else { name.clone() };
                let r = ui.add(egui::Label::new(RichText::new(text).size(size).color(ACCENT())).sense(Sense::click()));
                // the address above the name (below it the email would cover it); a click copies it
                if addr.trim().is_empty() {
                    hint_above(ui, &r, name);
                } else {
                    copy_spot(ui, &r, addr, || person_copies(name, addr));
                }
            }
        }
        if hidden > 0 || open {
            ui.add_space(10.0);
            let more = if open { t!("mail.reading.collapse") } else { t!("mail.reading.more_hidden", n = hidden) };
            let r = ui.add(egui::Label::new(RichText::new(more).size(size).color(ACCENT()).underline()).sense(Sense::click()));
            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                toggle = true;
            }
        }
    });
    });
    if toggle {
        ui.data_mut(|d| d.insert_temp(key, !open));
    }
    ui.add_space(2.0);
}

/// What can be copied of one person: the address, and with a name also "Name <address>" (the
/// form a mail client's "To" field takes).
pub(super) fn person_copies(name: &str, addr: &str) -> Vec<(String, String)> {
    // (no address: nothing to copy, never an empty clipboard)
    if addr.trim().is_empty() {
        return vec![];
    }
    let mut out = vec![(t!("mail.reading.copy_address").into_owned(), addr.to_string())];
    if !name.is_empty() && name != addr {
        // always quoted ("Kowalski, Jan", "Anna [Serwis]"), or a mail client reads it wrong
        let name = format!("\"{}\"", name.replace('\\', "\\\\").replace('"', "\\\""));
        out.push((t!("mail.reading.copy_name_address").into_owned(), format!("{name} <{addr}>")));
    }
    out
}

/// The right-click menu of a copyable spot: each (label, text) copies its text. `items` is
/// called only while the menu is open.
pub(super) fn copy_menu(resp: &egui::Response, items: impl FnOnce() -> Vec<(String, String)>) {
    resp.context_menu(|ui| {
        for (label, text) in items() {
            if ui.button(label).clicked() {
                ui.ctx().copy_text(text);
                ui.close();
            }
        }
    });
}

/// A spot in a header (subject, sender, address) that copies the first of `items` on a click
/// and offers all of them on a right click (`items` is called only then). Its hint above says
/// so, and after a click that it was copied (until the pointer leaves it: no timer to repaint).
pub(super) fn copy_spot(ui: &Ui, resp: &egui::Response, shown: &str, items: impl Fn() -> Vec<(String, String)>) {
    let key = id("copied-spot");
    // (with what is shown: another message's spot in the same place is not "copied")
    let spot = resp.id.with(shown);
    let done = ui.data(|d| d.get_temp::<egui::Id>(key)) == Some(spot);
    if done && !resp.hovered() {
        ui.data_mut(|d| d.remove::<egui::Id>(key));
    }
    if resp.hovered() {
        let hint = if done { format!("{shown}\n{}  {}", ic::CHECK, t!("mail.reading.code_copied")) } else { t!("mail.reading.click_to_copy", addr = shown).into_owned() };
        hint_above(ui, resp, &hint);
    }
    if resp.clone().on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
        if let Some((_, text)) = items().into_iter().next() {
            ui.ctx().copy_text(text);
            ui.data_mut(|d| d.insert_temp(key, spot));
        }
    }
    copy_menu(resp, items);
}

/// A hint shown above a button instead of below it. The formatted email is shown by a separate
/// browser view that always lies on top of the app's own drawing, so a hint pointing down into
/// it would be hidden.
pub(super) fn hint_above(ui: &Ui, resp: &egui::Response, text: &str) {
    if !resp.hovered() || text.is_empty() {
        return;
    }
    let galley = ui.painter().layout_no_wrap(text.to_string(), FontId::proportional(13.0), TEXT());
    let size = galley.size() + Vec2::new(16.0, 8.0);
    let screen = ui.ctx().content_rect();
    // (min/max, not clamp: a hint wider than the window, e.g. a sender's very long name, would panic)
    let x = (resp.rect.center().x - size.x / 2.0).min(screen.right() - size.x - 4.0).max(screen.left() + 4.0);
    let r = Rect::from_min_size(Pos2::new(x, resp.rect.top() - size.y - 6.0), size);
    #[allow(deprecated)]
    let layer = egui::LayerId::new(egui::Order::Tooltip, egui::Id::new("hint-above"));
    let p = ui.ctx().layer_painter(layer);
    p.rect_filled(r.translate(Vec2::new(0.0, 1.5)), CornerRadius::same(5), Color32::from_black_alpha(18));
    p.rect_filled(r, CornerRadius::same(5), BG());
    p.rect_stroke(r, CornerRadius::same(5), Stroke::new(1.0, BORDER()), egui::StrokeKind::Inside);
    p.galley(r.min + Vec2::new(8.0, 4.0), galley, TEXT());
}
