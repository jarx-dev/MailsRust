use super::*;

pub(super) struct SignaturePanel {
    editable: bool,
    html: String,
    images: Vec<(String, String)>,
    preparing: Option<Receiver<String>>,
    web: Option<crate::compose_view::ComposeView>,
    ready: bool,
    last_frame: std::time::Instant,
    waiting: std::time::Duration,
    demo: Option<SignatureShot>,
}

// Egui screenshots do not include native child windows. Capture the demo
// WebView once after it loads so --screenshot shows the same signature.
#[derive(Default)]
struct SignatureShot {
    frames: u32,
    png: Arc<Mutex<Option<Vec<u8>>>>,
    texture: Option<egui::TextureHandle>,
}

impl SignaturePanel {
    pub(super) fn hide(&mut self) {
        if let Some(web) = &mut self.web { web.place(None); }
    }

    fn show(ui: &mut Ui, hwnd: Option<isize>, slot: &mut Option<Self>, html: &str, images: &[(String, String)], editable: bool) -> bool {
        use crate::compose_view::{ComposeView, show_cids, signature_page};
        let Some(hwnd) = hwnd else { ui.label("…"); ui.ctx().request_repaint_after(std::time::Duration::from_millis(160)); return true };
        let fresh = slot.as_ref().is_none_or(|p| p.editable != editable || (!editable && (p.html != html || p.images != images)));
        if fresh {
            let (tx, rx) = channel();
            let ctx = ui.ctx().clone();
            let (body, files) = (html.to_owned(), images.to_vec());
            std::thread::spawn(move || {
                let page = signature_page(&show_cids(&body, &files), editable);
                let file = crate::model::cache_put(page.as_bytes(), "html");
                if std::path::Path::new(&file).is_file() { let _ = tx.send(file); }
                drop(tx);
                ctx.request_repaint();
            });
            let demo = (crate::unseen() && std::env::var("POCZTA_START").as_deref() == Ok("account-signature")).then(SignatureShot::default);
            let (html, images) = if editable { Default::default() } else { (html.to_owned(), images.to_vec()) };
            *slot = Some(Self { editable, html, images, preparing: Some(rx), web: None, ready: false, last_frame: std::time::Instant::now(), waiting: Default::default(), demo });
        }
        let panel = slot.as_mut().unwrap();
        if !panel.ready {
            panel.waiting += panel.last_frame.elapsed().min(std::time::Duration::from_millis(200));
            panel.last_frame = std::time::Instant::now();
        }
        if let Some(rx) = &panel.preparing {
            match rx.try_recv() {
                Ok(file) => {
                    panel.preparing = None;
                    panel.waiting = Default::default();
                    panel.web = ComposeView::from_file(hwnd, &file, ui.ctx().clone()).ok();
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => panel.preparing = None,
                Err(_) if panel.waiting.as_secs() >= 12 => panel.preparing = None,
                Err(_) => {}
            }
        }
        if panel.preparing.is_none() && panel.web.is_none() { return false }
        let height = if editable { 320.0_f32 } else { 245.0_f32 };
        let (rect, response) = ui.allocate_exact_size(Vec2::new(ui.available_width(), height.min((ui.clip_rect().height()-110.0).max(145.0))), Sense::hover());
        if fresh && editable { response.scroll_to_me_animation(Some(Align::Center), egui::style::ScrollAnimation::none()); }
        let visible = rect.intersect(ui.clip_rect());
        if let Some(view) = &mut panel.web {
            let front = ui.ctx().memory(|m| m.top_modal_layer() == Some(ui.layer_id()));
            view.place((front && visible.width() > 20.0 && visible.height() > 20.0).then_some(visible));
            for msg in view.messages() {
                match msg {
                    crate::compose_view::Msg::Html { .. } => panel.ready = true,
                    crate::compose_view::Msg::Clicked => ui.ctx().memory_mut(|m| {
                        if let Some(f) = m.focused() { m.surrender_focus(f); }
                    }),
                    _ => {}
                }
            }
            if !panel.ready {
                if panel.waiting.as_secs() >= 12 {
                    panel.web = None;
                    return false;
                }
                view.poll(false);
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(160));
                ui.put(rect, egui::Label::new("…"));
                return true;
            }
            if let Some(demo) = &mut panel.demo {
                demo.frames += 1;
                if matches!(demo.frames, 10 | 50 | 100) { view.capture(demo.png.clone()); }
                if let Some(bytes) = demo.png.lock().ok().and_then(|mut data| data.take()) {
                    if let Ok(img) = image::load_from_memory(&bytes) {
                        let img = img.to_rgba8();
                        let px = egui::ColorImage::from_rgba_unmultiplied([img.width() as usize, img.height() as usize], img.as_raw());
                        demo.texture = Some(ui.ctx().load_texture("signature-demo", px, egui::TextureOptions::LINEAR));
                    }
                }
                if let Some(tex) = &demo.texture {
                    ui.painter().image(tex.id(), visible, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                }
            }
        } else {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
            ui.put(rect, egui::Label::new("…"));
        }
        true
    }
}

fn finish_signature(a: &mut crate::model::Account, edit: &mut Option<crate::signature::Editor>, panel: &mut Option<SignaturePanel>) -> bool {
    let Some(e) = edit else { return false };
    let Some((started, rx)) = &e.saving else { return false };
    let result = match rx.try_recv() {
        Ok(result) => result,
        Err(std::sync::mpsc::TryRecvError::Empty) if started.elapsed().as_secs() < 80 => return false,
        Err(_) => None,
    };
    e.saving = None;
    if !e.email.eq_ignore_ascii_case(&a.email) { return false }
    if let Some(found) = result {
        found.apply(a);
        a.signature_auto = false;
        *edit = None;
        *panel = None;
        true
    } else {
        e.save_failed = true;
        if let Some(view) = panel.as_ref().and_then(|p| p.web.as_ref()) { view.run_js("document.body.inert=false"); }
        false
    }
}

fn signature_editor(ui: &mut Ui, a: &mut crate::model::Account, edit: &mut Option<crate::signature::Editor>,
                    panel: &mut Option<SignaturePanel>, hwnd: Option<isize>) -> bool {
    use crate::signature::{Editor, Found};
    ui.checkbox(&mut a.signature_on, t!("ui.settings.account.signature_on"));
    if crate::signature::present(a) && !crate::signature::usable(a) {
        ui.small(t!("ui.settings.account.signature_verify"));
    }
    let mut changed = false;
    if edit.as_ref().is_some_and(|e| !e.email.eq_ignore_ascii_case(&a.email)) {
        *edit = None;
        *panel = None;
    }
    if let Some(e) = edit {
        let rich = SignaturePanel::show(ui, hwnd, panel, &e.html, &e.images, true);
        let web = panel.as_ref().filter(|p| p.ready).and_then(|p| p.web.as_ref());
        if rich {
            ui.small(t!("ui.settings.account.signature_html"));
        } else {
            if e.images.len() > 1 { e.images.clear(); }
            ui.small(t!("ui.settings.account.signature_local"));
            ui.add(egui::TextEdit::multiline(&mut e.text).desired_rows(4).desired_width(f32::INFINITY));
        }
        if let Some(result) = e.picking.as_ref().and_then(|rx| match rx.try_recv() {
            Ok(result) => Some(result),
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err(())),
            Err(_) => None,
        }) {
            e.picking = None;
            e.failed = result.is_err();
            if let Ok(Some(image)) = result {
                if let Some(view) = web {
                    view.insert_image(&image.1, 96);
                    e.images.push(image);
                } else { e.images = vec![image]; }
            }
        }
        let mut done = false;
        ui.horizontal_wrapped(|ui| {
            let ready = e.picking.is_none() && e.saving.is_none() && (!rich || web.is_some());
            if ui.add_enabled(ready, egui::Button::new(t!("ui.settings.account.signature_photo"))).clicked() {
                let (tx, rx) = std::sync::mpsc::channel();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let paths = crate::compose_view::pick_files(None, true);
                    let image = paths.first().and_then(|path| {
                        if std::fs::metadata(path).ok()?.len() > 2_000_000 { return None }
                        crate::signature::picture(&std::fs::read(path).ok()?)
                    });
                    let _ = tx.send(if paths.is_empty() { Ok(None) } else { image.map(Some).ok_or(()) });
                    ctx.request_repaint();
                });
                e.picking = Some(rx);
            }
            if !rich && !e.images.is_empty() && ui.button(t!("ui.settings.account.signature_clear_photo")).clicked() {
                e.images.clear();
            }
            if ui.add_enabled(ready && (rich || !e.text.trim().is_empty() || !e.images.is_empty()), egui::Button::new(t!("ui.settings.account.signature_save"))).clicked() {
                if let Some(view) = web {
                    let (tx, rx) = channel();
                    let images = e.images.clone();
                    let ctx = ui.ctx().clone();
                    let online = !crate::unseen() && std::env::var("POCZTA_OFFLINE").is_err();
                    e.save_failed = !view.read_signature(move |html| {
                        let (tx, images, ctx) = (tx.clone(), images.clone(), ctx.clone());
                        std::thread::spawn(move || {
                            let _ = tx.send(serde_json::from_str(&html).ok().and_then(|html| Found::edited(html, &images, online)));
                            ctx.request_repaint();
                        });
                    });
                    if !e.save_failed { e.saving = Some((std::time::Instant::now(), rx)); }
                } else {
                    Found::local(std::mem::take(&mut e.text), std::mem::take(&mut e.images)).apply(a);
                    a.signature_auto = false;
                    changed = true;
                    done = true;
                }
            }
            if let Some((started, _)) = &e.saving {
                ui.label("…");
                ui.ctx().request_repaint_after(std::time::Duration::from_secs(80).saturating_sub(started.elapsed()));
            }
            done |= ui.button(t!("ui.settings.account.cancel")).clicked();
        });
        if e.failed { ui.colored_label(FLAG, t!("ui.settings.account.signature_invalid")); }
        if e.save_failed { ui.colored_label(FLAG, t!("ui.settings.account.signature_save_failed")); }
        if done { *edit = None; *panel = None; }
    } else {
        ui.horizontal_wrapped(|ui| {
            if ui.add_enabled(!a.email.trim().is_empty(), egui::Button::new(t!("ui.settings.account.signature_edit"))).clicked() {
                *edit = Some(Editor::new(a));
                *panel = None;
            }
            if crate::signature::present(a) && ui.small_button(t!("ui.settings.account.signature_remove")).clicked() {
                Found::default().apply(a);
                *panel = None;
                a.signature_auto = false;
                changed = true;
            }
        });
    }
    changed
}

fn signature_notice(ui: &mut Ui, notice: Option<&str>) {
    match notice {
        Some("missing") => { ui.label(t!("ui.settings.account.signature_missing")); }
        Some("image") => { ui.colored_label(FLAG, t!("ui.settings.account.signature_partial")); }
        Some("failed") => { ui.colored_label(FLAG, t!("ui.settings.account.signature_failed")); }
        _ => {}
    }
}

impl MailApp {
    pub(super) fn poll_signature_save(&mut self) {
        if finish_signature(&mut self.store.account, &mut self.sig_edit, &mut self.sig_panel) {
            self.save_now = true;
            self.sig_rx = None;
            self.sig_notice = None;
        }
        if let Some((_, a)) = &mut self.extra_edit {
            if finish_signature(a, &mut self.extra_sig_edit, &mut self.extra_sig_panel) {
                self.extra_sig_rx = None;
                self.extra_sig_notice = None;
            }
        }
    }

    /// "Copy link for AI": shares the email on this computer's Tailscale address and copies a
    /// short note with the link. Without Tailscale, the email's text is copied instead.
    pub(super) fn copy_for_ai(&mut self, id: u64) {
        let Some(m) = self.msg(id).cloned() else { return };
        let port = self.prefs.ai_port;
        let started = crate::share::tailscale_ip()
            .ok_or_else(|| t!("ui.settings.tailscale_off").into_owned())
            .and_then(|ip| self.hub.start(ip, port));
        match started {
            Err(e) => {
                // no link without Tailscale: say why, rather than copying something else
                crate::diag::log(format!("copy for AI: {e}"));
                self.set_status(t!("ui.settings.link_failed", e = e));
                return;
            }
            Ok(addr) if addr.port() != port => {
                self.prefs.ai_port = addr.port();
                self.save_now = true;
            }
            Ok(_) => {}
        }
        let now = Local::now().timestamp();
        // the same email keeps its link while it is valid
        let token = match self.prefs.ai_shares.iter().find(|s| s.1 == id && now - s.2 < crate::share::DAYS * 86400) {
            Some(s) => s.0.clone(),
            None => {
                let t = crate::share::new_token();
                self.prefs.ai_shares.push((t.clone(), id, now));
                self.save_now = true;
                t
            }
        };
        self.hub.set_account(&self.store.account);
        let shared = crate::share::Shared::of(&m);
        if !m.partial {
            self.hub.warm(&shared);
        }
        self.hub.put(&token, shared);
        // the link is the whole email as a .eml file (with attachments and pictures)
        let Some(url) = self.hub.url(&token).map(|u| format!("{u}.eml")) else { return };
        // just the one link: the page behind it lists everything else (attachments, pictures,
        // formatted version, how to leave a reply draft)
        self.ctx.copy_text(url);
        self.flash(&t!("ui.settings.ai_link_copied"));
        // a big message with only its header here: get the rest, the shared copy follows
        self.fetch_full_if_partial(m.id, true);
    }

    /// Agent access (MCP): when switched on, the server runs on the Tailscale address and lets in
    /// whoever has the key; switched off, agents are turned away (shared links keep working).
    pub(super) fn start_agents(&mut self) {
        if std::env::var_os("POCZTA_OFFLINE").is_some() { return; }
        // (a picture has its own made-up key, see `MailApp::new`)
        if self.shot.is_some() {
            return;
        }
        self.agents_tried = std::time::Instant::now();
        // (a window that only reads the mailbox another window has open never lets agents in)
        let key = if self.prefs.mcp_on && !self.read_only { crate::secret::unprotect(&self.prefs.mcp_key) } else { None };
        let on = key.is_some();
        self.hub.set_key(key);
        if !on {
            // (switched on, but no key could be made or read back: said in the settings)
            self.agents_err = (self.prefs.mcp_on && !self.read_only).then(|| t!("ui.settings.ai.agents_no_key").into_owned());
            return;
        }
        let Some(ip) = crate::share::tailscale_ip() else {
            self.agents_err = Some(t!("ui.settings.tailscale_off").into_owned());
            return;
        };
        match self.hub.start(ip, self.prefs.ai_port) {
            Ok(addr) => {
                if addr.port() != self.prefs.ai_port {
                    self.prefs.ai_port = addr.port();
                    self.save_now = true;
                }
                self.hub.set_account(&self.store.account);
                self.agents_err = None;
            }
            Err(e) => self.agents_err = Some(e),
        }
    }

    /// Settings → AI: agents' access to the mailbox.
    fn agents_settings_ui(&mut self, ui: &mut Ui) {
        ui.add_space(10.0);
        ui.separator();
        ui.label(RichText::new(t!("ui.settings.ai.agents_title")).strong());
        ui.label(RichText::new(t!("ui.settings.ai.agents_intro")).small().color(MUTED()));
        let mut on = self.prefs.mcp_on;
        if ui.checkbox(&mut on, t!("ui.settings.ai.agents_on")).changed() {
            self.prefs.mcp_on = on;
            if on && crate::secret::unprotect(&self.prefs.mcp_key).is_none() {
                self.prefs.mcp_key = crate::share::new_key().map(|k| crate::secret::protect(&k)).unwrap_or_default();
            }
            self.save_now = true;
            self.start_agents();
        }
        if !self.prefs.mcp_on {
            return;
        }
        // (a picture shows a made-up address: it never starts the server)
        let url = self.hub.mcp_url().or_else(|| self.shot.is_some().then(|| "http://laptop.example.ts.net:8766/mcp".to_string()));
        let (Some(url), Some(key)) = (url, self.hub.key()) else {
            if let Some(e) = &self.agents_err {
                ui.label(RichText::new(e.as_str()).small().color(FLAG));
            }
            return;
        };
        ui.horizontal(|ui| {
            ui.label(t!("ui.settings.ai.agents_address"));
            ui.label(RichText::new(&url).monospace());
        });
        let mut copied = None;
        ui.horizontal_wrapped(|ui| {
            if ui.button(t!("ui.settings.ai.agents_claude")).on_hover_text(t!("ui.settings.ai.agents_copy_hint")).clicked() {
                copied = Some(format!("claude mcp add --transport http --scope user poczta {url} --header \"Authorization: Bearer {key}\""));
            }
            if ui.button(t!("ui.settings.ai.agents_codex")).on_hover_text(t!("ui.settings.ai.agents_copy_hint")).clicked() {
                copied = Some(format!("[mcp_servers.poczta]\nurl = \"{url}\"\nhttp_headers = {{ Authorization = \"Bearer {key}\" }}\n"));
            }
            if ui.button(t!("ui.settings.ai.agents_key")).on_hover_text(t!("ui.settings.ai.agents_copy_hint")).clicked() {
                copied = Some(key.clone());
            }
            if ui.button(t!("ui.settings.ai.agents_new_key")).on_hover_text(t!("ui.settings.ai.agents_new_key_hint")).clicked() {
                self.prefs.mcp_key = crate::share::new_key().map(|k| crate::secret::protect(&k)).unwrap_or_default();
                self.save_now = true;
                self.start_agents();
                if self.hub.key().is_some() {
                    self.flash(&t!("ui.settings.ai.agents_new_key_done"));
                }
            }
        });
        if let Some(c) = copied {
            ui.ctx().copy_text(c);
            self.flash(&t!("ui.settings.ai.agents_copied"));
        }
    }

    /// Links shared before (and not expired) work again after the app restarts.
    pub(super) fn restore_ai_shares(&mut self) {
        if std::env::var_os("POCZTA_OFFLINE").is_some() { return; }
        let now = Local::now().timestamp();
        let ids: std::collections::HashSet<u64> = self.store.messages.iter().map(|m| m.id).collect();
        // (a message whose attachment list just lost pictures: its old links would give other files)
        let changed = self.db.as_ref().map(|d| &d.pictures_hidden);
        let before = self.prefs.ai_shares.len();
        self.prefs.ai_shares.retain(|s| now - s.2 < crate::share::DAYS * 86400 && ids.contains(&s.1) && !changed.is_some_and(|c| c.contains(&s.1)));
        // (written at once: the next start no longer knows which lists changed)
        if changed.is_some_and(|c| !c.is_empty()) && self.prefs.ai_shares.len() != before {
            self.save_now = true;
        }
        if self.prefs.ai_shares.is_empty() || self.shot.is_some() {
            return;
        }
        let Some(ip) = crate::share::tailscale_ip() else { return };
        match self.hub.start(ip, self.prefs.ai_port) {
            Ok(addr) if addr.port() != self.prefs.ai_port => {
                // another program took the old port: the old links can't work any more
                self.prefs.ai_port = addr.port();
                self.prefs.ai_shares.clear();
                self.save_now = true;
                return;
            }
            Ok(_) => {}
            Err(_) => return,
        }
        self.hub.set_account(&self.store.account);
        for (token, id, _) in self.prefs.ai_shares.clone() {
            // (the text is still on disk after a restart; the shared copy needs it)
            self.ensure_body(id);
            if let Some(m) = self.msg(id) {
                self.hub.put(&token, crate::share::Shared::of(m));
            }
        }
    }

    /// Fills in the Google client from a built-in setup or a file downloaded from Google Cloud.
    pub(super) fn find_google_client(&mut self) -> bool {
        if let Some((id, secret)) = crate::oauth::builtin_client().or_else(crate::oauth::find_downloaded_client) {
            self.store.account.oauth_client_id = id;
            self.store.account.oauth_client_secret = secret;
            self.set_status(t!("ui.settings.google_client_found"));
            true
        } else {
            false
        }
    }

    /// What the sync did, step by step with timings, plus a read-only speed test.
    pub(super) fn diag_ui(&mut self, ctx: &egui::Context) {
        if !self.diag_open {
            return;
        }
        let mut open = true;
        let lines = crate::diag::lines();
        let testing = self.diag_testing.load(std::sync::atomic::Ordering::Relaxed);
        crate::theme::dialog(ctx, "diag", &t!("ui.settings.diag.title"), 760.0, &mut open, |ui| {
                ui.horizontal(|ui| {
                    let can = self.store.account.can_connect() && !testing;
                    if ui
                        .add_enabled(can, egui::Button::new(RichText::new(t!("ui.settings.diag.speed_test")).color(Color32::WHITE)).fill(PRIMARY))
                        .on_hover_text(t!("ui.settings.diag.speed_hint"))
                        .clicked()
                    {
                        let acc = self.store.account.clone();
                        let flag = self.diag_testing.clone();
                        let ctx = ctx.clone();
                        flag.store(true, std::sync::atomic::Ordering::Relaxed);
                        std::thread::spawn(move || {
                            let r = std::panic::catch_unwind(|| crate::net::benchmark(&acc, 200))
                                .unwrap_or_else(|_| Err("nieoczekiwany błąd".into()));
                            if let Err(e) = r {
                                crate::diag::log(format!("speed test failed: {e}"));
                            }
                            flag.store(false, std::sync::atomic::Ordering::Relaxed);
                            ctx.request_repaint();
                        });
                    }
                    if testing {
                        ui.spinner();
                        ui.label(RichText::new(t!("ui.settings.diag.running")).color(MUTED()));
                    }
                    if ui.button(t!("ui.settings.diag.copy")).clicked() {
                        self.flash = Some((t!("ui.settings.diag.copied").into_owned(), self.clock()));
                        ui.ctx().copy_text(lines.join("
"));
                    }
                    if ui.button(t!("ui.settings.diag.open_log")).clicked() {
                        let _ = std::process::Command::new("notepad").arg(crate::diag::file()).spawn();
                    }
                });
                ui.label(
                    RichText::new(t!("ui.settings.diag.intro"))
                        .small()
                        .color(MUTED()),
                );
                ui.separator();
                egui::ScrollArea::vertical().stick_to_bottom(true).auto_shrink([false, false]).show(ui, |ui| {
                    if lines.is_empty() {
                        ui.label(RichText::new(t!("ui.settings.diag.empty")).color(MUTED()));
                    }
                    for l in &lines {
                        let strong = l.contains("──");
                        let mut t = RichText::new(l).monospace().size(11.5);
                        if strong {
                            t = t.strong().color(PRIMARY);
                        } else if l.contains("failed") {
                            t = t.color(Color32::from_rgb(190, 40, 40));
                        }
                        ui.label(t);
                    }
                });
            });
        if testing {
            ctx.request_repaint_after(std::time::Duration::from_millis(250));
        }
        if !open {
            self.diag_open = false;
        }
    }

    /// Google Calendar read from its secret iCal address, every 15 minutes (every 2 while the
    /// calendar is open) and on "Odśwież".
    pub(super) fn gcal_tick(&mut self) {
        if !self.gcal_loaded {
            self.gcal_loaded = true;
            self.gcal_text = crate::secret::unprotect(&self.prefs.gcal_saved).unwrap_or_default();
            if let Ok(t) = std::env::var("POCZTA_GCAL_TEST") {
                self.gcal_text = t;
            }
        }
        if let Some(res) = self.gcal_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.gcal_rx = None;
            match res {
                Ok((evs, uids)) => {
                    let n = evs.len();
                    // (meetings put in from invitations stay, unless Google now has them itself,
                    // answered or declined)
                    let google_has = |e: &Event| uids.iter().any(|u| e.id == crate::gcal::invite_id(u, e.date)) || evs.iter().any(|g| super::reading::same_meeting(g, e));
                    self.store.events.retain(|e| !e.google || (crate::gcal::is_invite(e.id) && !google_has(e)));
                    self.store.events.extend(evs);
                    self.gcal_uids = uids;
                    // (a meeting moved there is reminded of at its new time)
                    self.remind_next = 0.0;
                    self.gcal_said = Some(Ok(format!("{}, {}", i18n::plural("ui.settings.google_events", n), Local::now().format("%H:%M"))));
                    crate::diag::log(format!("Google calendar: {n} events"));
                    self.save_now = true;
                    self.touched = true;
                }
                Err(e) => {
                    crate::diag::log(format!("Google calendar: {e}"));
                    self.gcal_said = Some(Err(e));
                }
            }
        }
        // answers about events written to Google: the copy made here gives way to Google's own
        let pushed: Vec<(Option<u64>, Result<(), String>)> = self.gcal_push.as_ref().map(|(_, rx)| rx.try_iter().collect()).unwrap_or_default();
        for (local, res) in pushed {
            match res {
                Ok(()) => {
                    if let Some(id) = local {
                        self.store.events.retain(|e| e.id != id);
                    }
                    self.gcal_last = -1e9;
                    self.set_status(t!("ui.settings.gcal.saved"));
                }
                Err(e) => {
                    crate::diag::log(format!("Google calendar save: {e}"));
                    self.set_status(t!("ui.settings.gcal.save_failed", e = e));
                }
            }
            self.touched = true;
        }
        self.invite_answers();
        if self.prefs.gcal_key.is_empty() {
            self.prefs.gcal_key = crate::share::new_token() + &crate::share::new_token();
            self.save_now = true;
        }
        let oauth = self.google_calendar();
        let urls: Vec<String> = crate::gcal::urls(&self.gcal_text).into_iter().filter(|u| !crate::gcal::is_script(u)).collect();
        if std::env::var_os("POCZTA_OFFLINE").is_some() || (!oauth && urls.is_empty()) || self.gcal_rx.is_some() || self.loading.is_some() || self.shot.is_some() {
            return;
        }
        let now = self.clock();
        // every 15 minutes; every 2 while the calendar is the thing being looked at (a meeting
        // moved by someone else shows soon), which costs one request per calendar shown
        let every = if self.module == Module::Calendar && !self.in_background(&self.ctx) { 2.0 * 60.0 } else { 15.0 * 60.0 };
        if now - self.gcal_last < every {
            self.ctx.request_repaint_after(std::time::Duration::from_secs_f64((every - (now - self.gcal_last)).clamp(5.0, 900.0)));
            return;
        }
        self.gcal_last = now;
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        let key = self.prefs.gcal_key.clone();
        let acc = self.store.account.clone();
        std::thread::spawn(move || {
            let _ = tx.send(if oauth { crate::google::calendar_events(&acc) } else { crate::gcal::sync(&urls, &key).map(|evs| (evs, HashSet::new())) });
            ctx.request_repaint();
        });
        self.gcal_rx = Some(rx);
    }

    /// A note in the corner 10 minutes before each meeting of the calendar, once a meeting. The
    /// app is woken (`request_repaint_after`) when the next one is due, and looks again at the
    /// latest every 15 minutes (as the calendar's own reading does) or when an event comes or
    /// goes; in other frames nothing is done.
    pub(super) fn meeting_reminders(&mut self) {
        if !self.prefs.meeting_reminders || self.loading.is_some() {
            return;
        }
        let now = self.clock();
        if now < self.remind_next && self.store.events.len() == self.remind_events {
            // (asked again each time: an earlier repaint replaces the wake-up asked for)
            self.ctx.request_repaint_after(std::time::Duration::from_secs_f64(self.remind_next - now));
            return;
        }
        self.remind_events = self.store.events.len();
        let here = Local::now().naive_local();
        let (due, next) = calendar::reminders(&self.store.events, here, Duration::minutes(10));
        let due: Vec<Event> = due.into_iter().filter(|e| self.reminded.insert((e.title.clone(), e.date.and_time(e.start)))).cloned().collect();
        let wait = next.map(|n| (n - here).num_milliseconds() as f64 / 1000.0).unwrap_or(900.0).clamp(1.0, 900.0);
        self.remind_next = now + wait;
        self.ctx.request_repaint_after(std::time::Duration::from_secs_f64(wait));
        let Some(e) = due.first() else { return };
        let when = format!("{}–{}", e.start.format("%H:%M"), (e.start + Duration::minutes(e.minutes)).format("%H:%M"));
        crate::diag::log(format!("meeting reminder: {} meeting(s), the first at {}", due.len(), e.start.format("%H:%M")));
        if crate::unseen() {
            return;
        }
        crate::notify::sound();
        let title = if due.len() > 1 { format!("{} (+{})", e.title, due.len() - 1) } else { e.title.clone() };
        let [r, g, b, _] = EVENT_COLORS[e.color % EVENT_COLORS.len()].to_array();
        crate::popup::show(
            crate::popup::Note {
                head: t!("cal.remind.head", time = e.start.format("%H:%M").to_string()).into_owned(),
                from: title,
                subject: if e.location.is_empty() { when } else { format!("{when} · {}", e.location) },
                dark: self.prefs.dark,
                logo: None,
                initials: crate::model::initials(&e.title),
                color: (r as u32) << 16 | (g as u32) << 8 | b as u32,
            },
            20,
            self.popup_click.0.clone(),
            self.ctx.clone(),
        );
        self.popup = Some(NewMail { ids: vec![], chat: None, day: Some(e.date) });
    }

    /// The calendar comes from Google through the sign-in (allowed and switched on).
    pub(super) fn google_calendar(&self) -> bool {
        let a = &self.store.account;
        self.prefs.google_calendar && crate::google::ready(a) && crate::google::has_scope(a, crate::google::SCOPE_CALENDAR)
    }

    /// The contacts are shared with Google through the sign-in (allowed and switched on).
    pub(super) fn google_contacts(&self) -> bool {
        let a = &self.store.account;
        self.prefs.google_contacts && crate::google::ready(a) && crate::google::has_scope(a, crate::google::SCOPE_CONTACTS)
    }

    /// Writes an event to Google Calendar (in the background): `ev` with how many days a
    /// whole-day one lasts and the guests to invite, or without `ev` takes it out. `local`: the
    /// copy made here, removed once Google has it.
    pub(super) fn gcal_write(&mut self, local: Option<u64>, gid: String, ev: Option<(Event, i64, Vec<String>)>) {
        if !self.google_calendar() {
            return;
        }
        let acc = self.store.account.clone();
        let tx = self.gcal_push.get_or_insert_with(channel).0.clone();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            let res = match &ev {
                Some((e, days, guests)) => crate::google::save_event(&acc, &gid, e, *days, guests).map(|_| ()),
                None => crate::google::delete_event(&acc, &gid),
            };
            let _ = tx.send((local, res));
            ctx.request_repaint();
        });
    }

    /// "Kalendarz i kontakty Google": through the Google sign-in (as for the mail).
    pub(super) fn gcal_settings_ui(&mut self, ui: &mut Ui) {
        if let Some(r) = self.google_check_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.google_check = Some(r);
            self.google_check_rx = None;
        }
        let a = self.store.account.clone();
        let ready = crate::google::ready(&a);
        let (cal_ok, people_ok) = (crate::google::has_scope(&a, crate::google::SCOPE_CALENDAR), crate::google::has_scope(&a, crate::google::SCOPE_CONTACTS));
        // (for every calendar, with or without Google)
        if ui.checkbox(&mut self.prefs.meeting_reminders, t!("ui.settings.gcal.reminders")).on_hover_text(t!("ui.settings.gcal.reminders_hint")).changed() {
            self.remind_next = 0.0;
            self.save_now = true;
        }
        ui.add_space(4.0);
        ui.label(
            RichText::new(t!("ui.settings.gcal.intro"))
                .small()
                .color(MUTED()),
        );
        ui.add_space(4.0);
        let ok = Color32::from_rgb(0x2E, 0x9E, 0x5B);
        if !ready {
            ui.label(RichText::new(t!("ui.settings.gcal.not_signed_in")).color(FLAG));
            if ui.button(t!("ui.settings.gcal.open_account")).clicked() {
                self.account_open = true;
                self.gcal_open = false;
            }
            return;
        }
        ui.label(RichText::new(t!("ui.settings.gcal.account", email = a.email)).strong());
        for (label, granted) in [(t!("ui.settings.gcal.scope_mail"), true), (t!("ui.settings.gcal.scope_calendar"), cal_ok), (t!("ui.settings.gcal.scope_contacts"), people_ok)] {
            if granted {
                ui.label(RichText::new(t!("ui.settings.gcal.granted", label = label)).color(ok));
            } else {
                ui.label(RichText::new(t!("ui.settings.gcal.missing", label = label)).color(FLAG));
            }
        }
        if !(cal_ok && people_ok) {
            ui.add_space(6.0);
            ui.label(RichText::new(t!("ui.settings.gcal.once")).small());
            ui.horizontal_wrapped(|ui| {
                if ui.small_button(t!("ui.settings.gcal.enable_calendar")).clicked() {
                    crate::oauth::open_url("https://console.cloud.google.com/apis/library/calendar-json.googleapis.com");
                }
                if ui.small_button(t!("ui.settings.gcal.enable_people")).clicked() {
                    crate::oauth::open_url("https://console.cloud.google.com/apis/library/people.googleapis.com");
                }
            });
            ui.label(RichText::new(t!("ui.settings.gcal.step3")).small());
        }
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let label = if cal_ok && people_ok { t!("ui.settings.gcal.relogin") } else { t!("ui.settings.gcal.relogin_all") };
            let btn = egui::Button::new(RichText::new(label).color(Color32::WHITE)).fill(ACCENT());
            if ui.add_enabled(!self.signing_in && self.sig_edit.is_none(), btn).clicked() {
                self.signing_in = true;
                self.sign_in_error = None;
                net::google_sign_in(a.oauth_client_id.clone(), a.oauth_client_secret.clone(), self.tx.clone(), self.ctx.clone());
                self.set_status(t!("ui.settings.opening_google"));
            }
            if self.signing_in {
                ui.label(RichText::new(t!("ui.settings.gcal.finish_signin")).small().color(MUTED()));
            }
        });
        if let Some(e) = &self.sign_in_error {
            ui.colored_label(FLAG, e);
        }
        ui.add_space(6.0);
        let mut changed = false;
        changed |= ui.checkbox(&mut self.prefs.google_calendar, t!("ui.settings.gcal.sync_calendar")).changed();
        changed |= ui.checkbox(&mut self.prefs.google_contacts, t!("ui.settings.gcal.sync_contacts")).changed();
        if a.google_hd.as_deref().is_some_and(|d| !d.is_empty()) && ui.checkbox(&mut self.prefs.google_chat, t!("ui.settings.gcal.chat")).changed() {
            self.save_now = true;
        }
        if changed {
            self.save_now = true;
            self.gcal_last = -1e9;
            self.book_last = -1e9;
        }
        ui.add_space(4.0);
        ui.horizontal_wrapped(|ui| {
            let busy = self.google_check_rx.is_some();
            let auto = std::env::var("POCZTA_START").as_deref() == Ok("google-check") && {
                use std::sync::atomic::{AtomicBool, Ordering};
                static ONCE: AtomicBool = AtomicBool::new(false);
                !ONCE.swap(true, Ordering::Relaxed)
            };
            if ui.add_enabled(!busy, egui::Button::new(t!("ui.settings.gcal.check"))).on_hover_text(t!("ui.settings.gcal.check_hint")).clicked() || auto {
                let (tx, rx) = channel();
                let (acc, ctx) = (a.clone(), ui.ctx().clone());
                std::thread::spawn(move || {
                    let _ = tx.send(crate::google::check(&acc));
                    ctx.request_repaint();
                });
                self.google_check_rx = Some(rx);
                self.google_check = None;
            }
            if ui.add_enabled(self.gcal_rx.is_none(), egui::Button::new(t!("ui.settings.gcal.sync_now"))).clicked() {
                self.gcal_last = -1e9;
                self.book_last = -1e9;
                self.gcal_said = None;
                self.book_said = None;
            }
            if busy || self.gcal_rx.is_some() || self.book_rx.is_some() {
                ui.label(RichText::new(t!("ui.settings.gcal.working")).small().color(MUTED()));
                ui.ctx().request_repaint_after(std::time::Duration::from_millis(300));
            }
        });
        if let Some((cal, people)) = &self.google_check {
            for (what, r) in [(t!("ui.settings.gcal.scope_calendar"), cal), (t!("ui.settings.gcal.scope_contacts"), people)] {
                match r {
                    Ok(m) => {
                        ui.label(RichText::new(format!("✓  {m}")).small().color(ok));
                    }
                    Err(e) => {
                        ui.label(RichText::new(format!("✗  {what}: {e}")).small().color(FLAG));
                    }
                }
            }
        }
        for said in [&self.gcal_said, &self.book_said] {
            match said {
                Some(Ok(m)) => {
                    ui.label(RichText::new(format!("✓  {m}")).small().color(ok));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e.as_str()).small().color(FLAG));
                }
                None => {}
            }
        }
        ui.label(RichText::new(t!("ui.settings.gcal.readonly")).small().color(MUTED()));
    }

    /// „Poprawianie tekstu (AI)”: where CLIProxy is, its key and the model that corrects.
    pub(super) fn ai_settings_ui(&mut self, ui: &mut Ui) {
        if let Some((said, models)) = self.ai_check.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.ai_said = Some(said);
            if !models.is_empty() {
                self.ai_models = models;
            }
            self.ai_check = None;
        }
        let s = self.ai_set.get_or_insert_with(crate::ai::load);
        let mut changed = false;
        ui.label(RichText::new(t!("ui.settings.ai.title")).strong());
        ui.label(
            RichText::new(t!("ui.settings.ai.intro"))
                .small()
                .color(MUTED()),
        );
        ui.add_space(4.0);
        egui::Grid::new("accgrid-ai").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
            ui.label(t!("ui.settings.ai.url"));
            changed |= ui.add(egui::TextEdit::singleline(&mut s.url).hint_text("https://api.anthropic.com").desired_width(290.0)).changed();
            ui.end_row();
            ui.label(t!("ui.settings.ai.key"));
            changed |= ui.add(egui::TextEdit::singleline(&mut s.key).password(true).hint_text("sk-…").desired_width(290.0)).changed();
            ui.end_row();
            ui.label(t!("ui.settings.ai.model"));
            ui.horizontal(|ui| {
                changed |= ui.add(egui::TextEdit::singleline(&mut s.model).hint_text("claude-sonnet-5-5").desired_width(200.0)).changed();
                let mut list: Vec<String> = vec!["claude-sonnet-5-5".into(), "claude-opus-5-5".into(), "claude-haiku-5-5".into()];
                for m in &self.ai_models {
                    if !list.contains(m) {
                        list.push(m.clone());
                    }
                }
                egui::ComboBox::from_id_salt("ai-model").selected_text("").width(24.0).show_ui(ui, |ui| {
                    egui::ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                        for m in list {
                            if ui.selectable_label(s.model == m, &m).clicked() {
                                s.model = m;
                                changed = true;
                            }
                        }
                    });
                });
            });
            ui.end_row();
            let effort_box = |ui: &mut Ui, salt: &str, value: &mut String| -> bool {
                let mut ch = false;
                let label = crate::ai::effort_label;
                egui::ComboBox::from_id_salt(salt).selected_text(label(value.as_str())).width(200.0).show_ui(ui, |ui| {
                    for k in crate::ai::EFFORTS {
                        if ui.selectable_label(value.as_str() == k, label(k)).clicked() {
                            *value = k.to_string();
                            ch = true;
                        }
                    }
                });
                ch
            };
            ui.label(t!("ui.settings.ai.effort"));
            changed |= effort_box(ui, "ai-effort", &mut s.effort);
            ui.end_row();
            ui.label(t!("ui.settings.ai.translation"));
            ui.horizontal(|ui| {
                changed |= ui.add(egui::TextEdit::singleline(&mut s.translate_model).hint_text("claude-haiku-5-5").desired_width(200.0)).changed();
                egui::ComboBox::from_id_salt("ai-tr-model").selected_text("").width(24.0).show_ui(ui, |ui| {
                    for m in ["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"] {
                        if ui.selectable_label(s.translate_model == m, m).clicked() {
                            s.translate_model = m.to_string();
                            changed = true;
                        }
                    }
                });
            });
            ui.end_row();
            ui.label(t!("ui.settings.ai.translation_effort"));
            changed |= effort_box(ui, "ai-tr-effort", &mut s.translate_effort);
            ui.end_row();
        });
        ui.label(
            RichText::new(t!("ui.settings.ai.note"))
                .small()
                .color(MUTED()),
        );
        if changed {
            crate::ai::save(s);
            self.ai_said = None;
        }
        // wrapped: a long error in one line would push the window off the screen
        ui.horizontal_wrapped(|ui| {
            let checking = self.ai_check.is_some();
            if ui.add_enabled(!checking, egui::Button::new(t!("ui.settings.gcal.check")).small()).clicked() {
                let (tx, rx) = std::sync::mpsc::channel();
                let set = s.clone();
                let ctx = ui.ctx().clone();
                std::thread::spawn(move || {
                    let said = crate::ai::test(&set);
                    let models = crate::ai::models(&set).unwrap_or_default();
                    let _ = tx.send((said, models));
                    ctx.request_repaint();
                });
                self.ai_check = Some(rx);
                self.ai_said = None;
            }
            if checking {
                ui.label(RichText::new(t!("ui.settings.ai.checking")).small().color(MUTED()));
            }
            match &self.ai_said {
                Some(Ok(m)) => {
                    ui.label(RichText::new(format!("✓  {m}")).small().color(Color32::from_rgb(0x2E, 0x9E, 0x5B)));
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e.as_str()).small().color(FLAG));
                }
                None => {}
            }
        });
        if self.ai_check.is_some() {
            ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
        }
        self.agents_settings_ui(ui);
    }

    /// The AI settings and the Google Calendar each in a window of their own.
    pub(super) fn side_settings_ui(&mut self, ctx: &egui::Context) {
        if self.about_open {
            let mut open = true;
            crate::theme::dialog(ctx, "about", &t!("ui.settings.about.title"), 420.0, &mut open, |ui| {
                ui.label(RichText::new("Poczta").font(semibold(20.0)).color(TEXT()));
                ui.label(RichText::new(t!("ui.settings.about.tagline")).color(MUTED()));
                let (version, build) = crate::update::version();
                ui.label(RichText::new(t!("ui.settings.about.version", version = version)).color(MUTED())).on_hover_text(format!("Build {build}"));
                ui.add_space(10.0);
                ui.horizontal(|ui| {
                    ui.label(t!("ui.settings.about.author"));
                    ui.hyperlink_to("github.com/jarx-dev", "https://github.com/jarx-dev");
                });
                ui.horizontal(|ui| {
                    ui.label(t!("ui.settings.about.source"));
                    ui.hyperlink_to("github.com/jarx-dev/MailsRust", "https://github.com/jarx-dev/MailsRust");
                });
                ui.horizontal(|ui| {
                    ui.label(t!("ui.settings.about.like"));
                    ui.hyperlink_to(t!("ui.settings.about.coffee"), "https://buymeacoffee.com/jarx");
                });
                ui.label(RichText::new(t!("ui.settings.about.license")).color(MUTED()));
                ui.add_space(4.0);
            });
            if !open {
                self.about_open = false;
            }
        }
        if self.ai_open {
            let mut open = true;
            crate::theme::dialog(ctx, "ai", &t!("ui.settings.ai.dialog"), 600.0, &mut open, |ui| self.ai_settings_ui(ui));
            if !open {
                self.ai_open = false;
            }
        } else {
            self.ai_set = None;
        }
        if self.auto_open {
            let mut open = true;
            crate::theme::dialog(ctx, "autoresponder", &t!("ui.settings.autoresponder.dialog"), 640.0, &mut open, |ui| self.autoresponder_ui(ui));
            if !open {
                self.auto_open = false;
            }
        } else {
            self.auto_ui = None;
        }
        if self.gcal_open {
            let mut open = true;
            crate::theme::dialog(ctx, "google", &t!("ui.settings.gcal.dialog"), 620.0, &mut open, |ui| self.gcal_settings_ui(ui));
            if !open {
                self.gcal_open = false;
            }
        }
    }

    /// A further mail account (mail only, signed in with a password — for Gmail an app password).
    pub(super) fn extra_account_ui(&mut self, ctx: &egui::Context) {
        let Some((which, mut a)) = self.extra_edit.clone() else { return };
        let mut open = true;
        let (mut save, mut remove, mut cancel) = (false, false, false);
        let writable = self.queue_writable();
        crate::signature::bind(&mut a);
        let composing = !self.sending.is_empty() || which.is_some_and(|k| self.composers.iter().any(|c| {
            let index = k as u32 + 1;
            c.account == index || c.switching_sender.is_some() || c.draft_id.and_then(|id| self.msg(id)).is_some_and(|m| m.account == index)
        }));
        if let Some(reply) = self.extra_sig_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.extra_sig_rx = None;
            if reply.matches(&a) {
                self.extra_sig_notice = reply.notice();
                if let Some(f) = reply.result {
                    f.apply(&mut a);
                    a.signature_source = reply.source;
                    a.signature_auto = false;
                }
            }
        }
        let title = if which.is_some() { t!("ui.settings.account.title") } else { t!("ui.settings.account.title_add") };
        crate::theme::dialog(ctx, "extra-account", &title, 660.0, &mut open, |ui| {
            ui.label(RichText::new(t!("ui.settings.account.extra_intro")).small().color(MUTED()));
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add(egui::Button::new(RichText::new(t!("ui.settings.account.this_is_gmail")).color(Color32::WHITE)).fill(PRIMARY)).on_hover_text(t!("ui.settings.account.this_is_gmail_hint")).clicked() {
                    a.use_gmail();
                    a.use_oauth = false;
                }
                if ui.link(RichText::new(t!("ui.settings.account.app_password_google")).small()).clicked() {
                    crate::oauth::open_url("https://myaccount.google.com/apppasswords");
                }
            });
            ui.add_space(6.0);
            egui::Grid::new("extra-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                ui.label(t!("ui.settings.account.name"));
                ui.add(egui::TextEdit::singleline(&mut a.display_name).desired_width(320.0));
                ui.end_row();
                ui.label(t!("ui.settings.account.email"));
                let r = ui.add_enabled(!composing && self.extra_sig_edit.is_none(), egui::TextEdit::singleline(&mut a.email).hint_text(t!("ui.settings.email_hint")).desired_width(320.0));
                if r.changed() && (a.username.is_empty() || a.imap_host == "imap.gmail.com") {
                    a.username = a.email.clone();
                }
                ui.end_row();
                ui.label(t!("ui.settings.account.password"));
                ui.add(egui::TextEdit::singleline(&mut a.password).password(true).hint_text(t!("ui.settings.account.password_hint")).desired_width(320.0));
                ui.end_row();
            });
            egui::CollapsingHeader::new(t!("ui.settings.account.servers")).id_salt("extra-servers").default_open(a.imap_host.is_empty()).show(ui, |ui| {
                egui::Grid::new("extra-servers-grid").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(t!("ui.settings.account.imap"));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut a.imap_host).hint_text("imap.example.com").desired_width(220.0));
                        ui.add(egui::DragValue::new(&mut a.imap_port).range(1..=65535));
                    });
                    ui.end_row();
                    ui.label(t!("ui.settings.account.smtp"));
                    ui.horizontal(|ui| {
                        ui.add(egui::TextEdit::singleline(&mut a.smtp_host).hint_text("smtp.example.com").desired_width(220.0));
                        ui.add(egui::DragValue::new(&mut a.smtp_port).range(1..=65535));
                    });
                    ui.end_row();
                    ui.label(t!("ui.settings.account.login"));
                    ui.add(egui::TextEdit::singleline(&mut a.username).hint_text(t!("ui.settings.account.login_hint")).desired_width(300.0));
                    ui.end_row();
                });
            });
            ui.label(RichText::new(t!("ui.settings.account.password_stored")).small().color(MUTED()));
            ui.separator();
            ui.label(RichText::new(t!("ui.settings.account.signature")).strong());
            if signature_editor(ui, &mut a, &mut self.extra_sig_edit, &mut self.extra_sig_panel, self.main_hwnd) && !a.signature_auto {
                self.extra_sig_rx = None;
                self.extra_sig_notice = None;
            }
            ui.small(t!("ui.settings.account.signature_extra"));
            if self.extra_sig_edit.is_none() {
                if let Some(k) = which {
                    let same = self.same_account(k as u32 + 1, &net::account_id(&a));
                    if ui.add_enabled(same && self.extra_sig_rx.is_none(), egui::Button::new(t!("ui.settings.account.signature_refresh"))).clicked() {
                        self.extra_sig_rx = Some(self.signature_request(k as u32 + 1, &a, true));
                    }
                }
                if self.extra_sig_rx.is_some() { ui.spinner(); }
                signature_notice(ui, self.extra_sig_notice);
                if crate::signature::present(&a) {
                    if a.signature_html.is_empty() || !SignaturePanel::show(ui, self.main_hwnd, &mut self.extra_sig_panel, &a.signature_html, &a.signature_images, false) {
                        if a.signature_html.is_empty() { self.extra_sig_panel = None; }
                        self.show_signature(ui, a.signature_html.clone(), a.signature_text.clone(), a.signature_images.clone());
                    }
                } else { self.extra_sig_panel = None; }
            }
            if composing { ui.small(t!("ui.settings.account.signature_busy")); }
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                let address_ok = !composing || which.is_some_and(|k| self.account_ref(k as u32 + 1).email.eq_ignore_ascii_case(&a.email));
                let ready = address_ok && self.extra_sig_edit.is_none() && self.extra_sig_rx.is_none() && !a.email.trim().is_empty() && !a.imap_host.trim().is_empty() && !a.password.is_empty();
                if ui.add_enabled(writable && ready, egui::Button::new(RichText::new(t!("ui.settings.account.save_check")).color(Color32::WHITE)).fill(ACCENT())).clicked() {
                    save = true;
                }
                if ui.button(t!("ui.settings.account.cancel")).clicked() {
                    cancel = true;
                }
                if which.is_some() {
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let hint = if writable { t!("ui.settings.account.signature_busy") } else { t!("core.outbox.no_save") };
                        if ui.add_enabled(writable && !composing && self.extra_sig_edit.is_none(), egui::Button::new(RichText::new(t!("ui.settings.account.remove")).color(FLAG))).on_disabled_hover_text(hint).on_hover_text(t!("ui.settings.account.remove_hint")).clicked() {
                            remove = true;
                        }
                    });
                }
            });
        });
        if save || remove || cancel || !open {
            self.extra_sig_edit = None;
            self.extra_sig_rx = None;
            self.extra_sig_notice = None;
        }
        if save {
            a.use_oauth = false;
            if a.username.trim().is_empty() {
                a.username = a.email.trim().to_string();
            }
            if a.display_name.trim().is_empty() {
                a.display_name = a.email.trim().to_string();
            }
            match which {
                Some(k) if k < self.store.extra.len() => {
                    let old = net::account_id(&self.store.extra[k].account);
                    self.store.extra[k].account = a;
                    self.detach_changed_mailbox(k as u32 + 1, &old);
                }
                _ => {
                    self.store.extra.push(crate::model::ExtraAccount { account: a, ..Default::default() });
                    let acct = self.store.extra.len() as u32;
                    self.view = MailView::Folder(Folder::Inbox);
                    self.view_account = acct;
                }
            }
            self.extra_edit = None;
            self.save_now = true;
            self.touched = true;
            self.quiet_sync = false;
            self.send_receive();
            return;
        }
        if remove {
            if !self.queue_writable() { self.set_status(t!("core.outbox.no_save")); return; }
            if let Some(k) = which.filter(|k| *k < self.store.extra.len()) {
                let acct = k as u32 + 1;
                let removed: Vec<_> = self.store.messages.iter().filter(|m| m.account == acct).map(|m| m.id).collect();
                for id in removed {
                    self.cancel_delivery(id);
                    self.store.reply_headers.remove(&id);
                    self.store.native_sources.remove(&id);
                }
                self.readers.retain(|r| r.msg.account != acct);
                for r in self.readers.iter_mut().filter(|r| r.msg.account > acct) { r.msg.account -= 1; }
                self.store.extra.remove(k);
                // its messages go; the accounts after it move one place up
                self.store.messages.retain(|m| m.account != acct);
                for m in self.store.messages.iter_mut().filter(|m| m.account > acct) {
                    m.account -= 1;
                }
                self.pending_ops.retain(|(x, _)| *x != acct);
                for (x, _) in self.pending_ops.iter_mut().filter(|(x, _)| *x > acct) {
                    *x -= 1;
                }
                // Removal is disabled while a window uses this sender.
                for c in &mut self.composers {
                    if c.account > acct { c.account -= 1; }
                    if c.start_account > acct { c.start_account -= 1; }
                }
                // (downloads on their way name accounts by their old places: their answers are
                // dropped, see NetResult::Full, and opening a message asks again)
                self.fetching_full.clear();
                self.prefetching.clear();
                self.view_account = 0;
                self.view = MailView::Folder(Folder::Inbox);
                self.selected = None;
                self.save_now = true;
                self.touched = true;
                self.set_status(t!("ui.settings.account.removed"));
            }
            self.extra_edit = None;
            return;
        }
        if cancel || !open {
            self.extra_edit = None;
        } else {
            self.extra_edit = Some((which, a));
        }
    }

    /// Reads Gmail's rules of the main account, changing one first if asked.
    pub(super) fn rules_run(&mut self, change: net::RuleChange) {
        // test runs and pictures never reach Google (a copied mailbox may hold a real sign-in)
        if self.shot.is_some() || std::env::var("POCZTA_OFFLINE").is_ok() {
            self.rules.get_or_insert(Ok(Default::default()));
            return;
        }
        self.rules_busy = true;
        net::gmail_rules(self.store.account.clone(), change, self.tx.clone(), self.ctx.clone());
    }

    /// Google's sign-in once more, adding `scopes` (the chat, Gmail's rules) to what was allowed.
    pub(super) fn sign_in_more(&mut self, scopes: &'static str, status: std::borrow::Cow<str>) {
        let a = &self.store.account;
        self.signing_in = true;
        self.sign_in_error = None;
        net::google_sign_in_more(a.oauth_client_id.clone(), a.oauth_client_secret.clone(), a.email.clone(), scopes, self.tx.clone(), self.ctx.clone());
        self.set_status(status);
    }

    pub(super) fn rules_sign_in(&mut self) {
        self.sign_in_more(crate::google::SCOPE_RULES, t!("mail.rules.opening_login"));
    }

    /// Gmail's rules in a panel of their own (menu ☰): each rule as "When … / Then …", made,
    /// changed or removed here.
    pub(super) fn rules_window(&mut self, ctx: &egui::Context) {
        if !self.rules_open {
            return;
        }
        let mut open = true;
        crate::theme::dialog(ctx, "gmail-rules-panel", &t!("mail.rules.title"), 640.0, &mut open, |ui| self.rules_ui(ui));
        self.rules_open &= open;
    }

    /// The panel's content: every filter of the account, each can be changed or removed.
    fn rules_ui(&mut self, ui: &mut Ui) {
        if !crate::google::has_scope(&self.store.account, crate::google::SCOPE_RULES) {
            ui.label(RichText::new(t!("mail.rules.need_consent")).small().color(MUTED()));
            if ui.add_enabled(!self.signing_in && self.sig_edit.is_none(), egui::Button::new(t!("mail.rules.allow"))).clicked() {
                self.rules_sign_in();
            }
            return;
        }
        if self.rules.is_none() && !self.rules_busy {
            self.rules_run(net::RuleChange::None);
        }
        let busy = self.rules_busy;
        let mut change = None;
        let mut edit = None;
        ui.horizontal(|ui| {
            let new = egui::Button::new(RichText::new(t!("mail.rules.new")).color(Color32::WHITE)).fill(ACCENT()).min_size(Vec2::new(0.0, 30.0));
            if ui.add_enabled(!busy, new).clicked() {
                edit = Some(crate::google::RuleForm::default());
            }
            if ui.add_enabled(!busy, egui::Button::new(t!("mail.rules.refresh")).min_size(Vec2::new(0.0, 30.0))).clicked() {
                change = Some(net::RuleChange::None);
            }
            if busy {
                ui.spinner();
            }
        });
        ui.add_space(8.0);
        match &self.rules {
            None => {
                ui.spinner();
            }
            Some(Err(e)) => {
                ui.colored_label(FLAG, e);
            }
            Some(Ok(book)) if book.rules.is_empty() => {
                ui.label(RichText::new(t!("mail.rules.none")).color(MUTED()));
            }
            Some(Ok(book)) => {
                // (on a low screen the list scrolls inside, the buttons above stay in sight)
                let list_h = (ui.ctx().content_rect().height() - 320.0).clamp(140.0, 420.0);
                egui::ScrollArea::vertical().id_salt("gmail-rules").max_height(list_h).show(ui, |ui| {
                    for r in &book.rules {
                        // one card per rule: when (what it looks for), then (what it does)
                        Frame::new().stroke(Stroke::new(1.0, BORDER())).corner_radius(CornerRadius::same(6)).inner_margin(Margin::same(10)).show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.with_layout(Layout::right_to_left(Align::Min), |ui| {
                                ui.add_enabled_ui(!busy, |ui| {
                                    // a second click confirms: a rule made on Gmail's page is not easy to make again
                                    ui.menu_button(t!("mail.rules.delete"), |ui| {
                                        if ui.button(t!("mail.rules.delete_confirm")).clicked() {
                                            change = Some(net::RuleChange::Delete(r.id.clone()));
                                            ui.close();
                                        }
                                    });
                                    if ui.button(t!("mail.rules.edit")).clicked() {
                                        edit = Some(crate::google::RuleForm::from_filter(&r.raw));
                                    }
                                });
                                ui.with_layout(Layout::top_down(Align::Min), |ui| {
                                    for (head, text) in [(t!("mail.rules.card_when"), &r.when), (t!("mail.rules.card_then"), &r.then)] {
                                        ui.horizontal_wrapped(|ui| {
                                            ui.label(RichText::new(head).strong().color(ACCENT()));
                                            ui.add(egui::Label::new(text.as_str()).wrap());
                                        });
                                    }
                                });
                            });
                        });
                        ui.add_space(6.0);
                    }
                });
            }
        }
        ui.add_space(4.0);
        if ui.link(RichText::new(t!("mail.rules.open_gmail")).small()).clicked() {
            // authuser: the browser may be signed in to several Google accounts
            crate::oauth::open_url(&format!("https://mail.google.com/mail/?authuser={}#settings/filters", crate::google::enc(&self.store.account.email)));
        }
        ui.label(RichText::new(t!("mail.rules.note")).small().color(MUTED()));
        if let Some(c) = change {
            self.rules_run(c);
        }
        if edit.is_some() {
            self.rule_edit = edit;
            self.rule_edit_error = None;
        }
    }

    /// The rule editor, over the rules panel (or the message menu): Gmail's own conditions and actions.
    pub(super) fn rule_editor_ui(&mut self, ctx: &egui::Context) {
        let Some(mut f) = self.rule_edit.take() else { return };
        // the labels to choose from come with the rules
        if self.rules.is_none() && !self.rules_busy {
            self.rules_run(net::RuleChange::None);
        }
        let busy = self.rules_busy;
        let (labels, labels_error): (&[(String, String)], Option<&String>) = match &self.rules {
            Some(Ok(book)) => (&book.labels, book.labels_error.as_ref()),
            // the rules couldn't be read: the labels neither, said with a way to try again
            Some(Err(e)) => (&[], Some(e)),
            None => (&[], None),
        };
        let mut open = true;
        let mut cancel = false;
        let mut save = false;
        let mut reload = false;
        let title = if f.id.is_some() { t!("mail.rules.edit_title") } else { t!("mail.rules.new_title") };
        crate::theme::dialog(ctx, "rule-editor", &title, 520.0, &mut open, |ui| {
            // while it saves, what is typed would be lost when the editor closes: nothing to type
            if busy {
                ui.disable();
            }
            ui.label(RichText::new(t!("mail.rules.when_title")).strong());
            egui::Grid::new("rule-when").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                for (label, value) in [
                    (t!("mail.rules.field_from"), &mut f.from),
                    (t!("mail.rules.field_to"), &mut f.to),
                    (t!("mail.rules.field_subject"), &mut f.subject),
                    (t!("mail.rules.field_words"), &mut f.words),
                    (t!("mail.rules.field_not_words"), &mut f.not_words),
                ] {
                    ui.label(label);
                    ui.add(egui::TextEdit::singleline(value).desired_width(300.0));
                    ui.end_row();
                }
                ui.label(t!("mail.rules.field_size"));
                ui.horizontal(|ui| {
                    egui::ComboBox::from_id_salt("rule-size")
                        .selected_text(if f.smaller { t!("mail.rules.size_smaller") } else { t!("mail.rules.size_larger") })
                        .show_ui(ui, |ui| {
                            ui.selectable_value(&mut f.smaller, false, t!("mail.rules.size_larger"));
                            ui.selectable_value(&mut f.smaller, true, t!("mail.rules.size_smaller"));
                        });
                    // a size made on Gmail's page may be larger than the range: kept, not cut
                    ui.add(egui::DragValue::new(&mut f.size_kb).range(0..=50_000).clamp_existing_to_range(false).suffix(" KB"));
                    ui.add_space(12.0);
                    ui.checkbox(&mut f.attachment, t!("mail.rules.cb_attachment"));
                });
                ui.end_row();
            });
            ui.add_space(8.0);
            ui.label(RichText::new(t!("mail.rules.then_title")).strong());
            // two columns, so the save button fits without scrolling
            egui::Grid::new("rule-then").num_columns(2).spacing([24.0, 4.0]).show(ui, |ui| {
                ui.checkbox(&mut f.archive, t!("mail.rules.cb_archive"));
                ui.checkbox(&mut f.read, t!("mail.rules.cb_read"));
                ui.end_row();
                ui.checkbox(&mut f.star, t!("mail.rules.cb_star"));
                ui.checkbox(&mut f.never_spam, t!("mail.rules.cb_never_spam"));
                ui.end_row();
                ui.checkbox(&mut f.trash, t!("mail.rules.cb_trash"));
                ui.end_row();
            });
            egui::Grid::new("rule-then-fields").num_columns(2).spacing([12.0, 6.0]).show(ui, |ui| {
                ui.label(t!("mail.rules.field_label"));
                let name = |id: &str| labels.iter().find(|l| l.0 == id).map(|l| l.1.clone()).unwrap_or_else(|| id.to_string());
                let shown = if f.label.is_empty() { t!("mail.rules.no_label").into_owned() } else { name(&f.label) };
                egui::ComboBox::from_id_salt("rule-label").selected_text(shown).width(260.0).show_ui(ui, |ui| {
                    ui.selectable_value(&mut f.label, String::new(), t!("mail.rules.no_label"));
                    for (id, n) in labels {
                        ui.selectable_value(&mut f.label, id.clone(), n);
                    }
                });
                ui.end_row();
                if let Some(e) = labels_error {
                    ui.label("");
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t!("mail.rules.labels_failed", e = e)).small().color(FLAG));
                        if ui.add_enabled(!busy, egui::Button::new(t!("mail.rules.refresh")).small()).clicked() {
                            reload = true;
                        }
                    });
                    ui.end_row();
                }
                ui.label(t!("mail.rules.field_important"));
                let names = [t!("mail.rules.important_keep"), t!("mail.rules.important_always"), t!("mail.rules.important_never")];
                egui::ComboBox::from_id_salt("rule-important").selected_text(names[usize::from(f.important.min(2))].clone()).width(260.0).show_ui(ui, |ui| {
                    for (i, n) in names.iter().enumerate() {
                        ui.selectable_value(&mut f.important, i as u8, n.clone());
                    }
                });
                ui.end_row();
                ui.label(t!("mail.rules.field_forward"));
                ui.add(egui::TextEdit::singleline(&mut f.forward).hint_text(t!("mail.rules.forward_hint")).desired_width(260.0));
                ui.end_row();
            });
            ui.add_space(8.0);
            ui.checkbox(&mut f.apply, t!("mail.rules.apply")).on_hover_text(t!("mail.rules.apply_note"));
            if let Some(e) = &self.rule_edit_error {
                ui.colored_label(FLAG, e);
            }
            let problem = f.problem();
            ui.add_space(8.0);
            ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
                if ui.add(egui::Button::new(t!("mail.rules.cancel")).min_size(Vec2::new(0.0, 30.0))).clicked() {
                    cancel = true;
                }
                let btn = egui::Button::new(RichText::new(t!("mail.rules.save")).color(Color32::WHITE)).fill(ACCENT()).min_size(Vec2::new(0.0, 30.0));
                if ui.add_enabled(!busy && problem.is_none(), btn).clicked() {
                    save = true;
                }
                if busy {
                    ui.spinner();
                }
                if let Some(p) = problem {
                    ui.label(RichText::new(p).small().color(MUTED()));
                }
            });
        });
        if reload {
            self.rules_run(net::RuleChange::None);
        }
        if save {
            self.rule_edit_error = None;
            self.rules_run(net::RuleChange::Save(Box::new(f.clone())));
        }
        if open && !cancel {
            self.rule_edit = Some(f);
        }
    }

    pub(super) fn commit_account_edit(&mut self, draft: crate::model::Account) {
        let old_mailbox = net::account_id(&self.store.account);
        let a = &mut self.store.account;
        a.email = draft.email;
        a.display_name = draft.display_name;
        a.demo_name = draft.demo_name;
        a.username = draft.username;
        a.imap_host = draft.imap_host;
        a.imap_port = draft.imap_port;
        a.smtp_host = draft.smtp_host;
        a.smtp_port = draft.smtp_port;
        a.password = draft.password;
        a.use_oauth = draft.use_oauth;
        a.oauth_client_id = draft.oauth_client_id;
        a.oauth_client_secret = draft.oauth_client_secret;
        crate::signature::bind(a);
        self.detach_changed_mailbox(0, &old_mailbox);
        self.save_now = true;
    }

    pub(super) fn account_ui(&mut self, ctx: &egui::Context) {
        if !self.account_open {
            return;
        }
        let mut open = true;
        let mut save_and_check = false;
        crate::signature::bind(&mut self.store.account);
        let mut draft = self.account_edit.take().unwrap_or_else(|| self.store.account.clone());
        let mut start_sign_in = false;
        let mut refresh_signature = false;
        // the window fits on the screen; what does not fit scrolls
        crate::theme::dialog(ctx, "account", &t!("ui.settings.account.title"), 660.0, &mut open, |ui| {
                let signing_in = self.signing_in;
                if signing_in { ui.disable(); }
                let sign_in_error = self.sign_in_error.clone();
                let show_setup = self.oauth_setup;
                let a = &mut draft;
                let composing = self.composers.iter().any(|c| c.account == 0 || c.switching_sender.is_some());
                // (an account already on Gmail needs no Gmail preset: only "Zaloguj przez Google" stays)
                if a.imap_host != "imap.gmail.com" {
                    ui.horizontal(|ui| {
                        if ui
                            .add(egui::Button::new(RichText::new(t!("ui.settings.account.use_gmail")).color(Color32::WHITE)).fill(PRIMARY))
                            .on_hover_text(t!("ui.settings.account.use_gmail_hint"))
                            .clicked()
                        {
                            a.use_gmail();
                        }
                        ui.label(RichText::new(t!("ui.settings.account.or_own")).small().color(MUTED()));
                    });
                    ui.add_space(8.0);
                }
                egui::Grid::new("accgrid-top").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                    ui.label(t!("ui.settings.account.name"));
                    if ui.add(egui::TextEdit::singleline(&mut a.display_name).desired_width(300.0)).changed() {
                        // a name the person typed is theirs: a Google sign-in no longer replaces it
                        a.demo_name = false;
                    }
                    ui.end_row();
                    ui.label(t!("ui.settings.account.email"));
                    let r = ui.add_enabled(self.sig_edit.is_none() && !composing && a.oauth_refresh_token.is_empty(), egui::TextEdit::singleline(&mut a.email).hint_text(t!("ui.settings.gmail_hint")).desired_width(300.0));
                    if r.changed() {
                        self.sig_seen = None;
                        self.sig_rx = None;
                        self.sig_notice = None;
                    }
                    if r.changed() && a.imap_host == "imap.gmail.com" {
                        a.username = a.email.clone();
                    }
                    ui.end_row();
                    ui.label(t!("ui.settings.account.sign_in"));
                    ui.horizontal(|ui| {
                        ui.selectable_value(&mut a.use_oauth, true, t!("ui.settings.account.google"));
                        ui.selectable_value(&mut a.use_oauth, false, t!("ui.settings.account.password"));
                    });
                    ui.end_row();
                });
                ui.add_space(6.0);
                if a.use_oauth {
                    if !a.oauth_refresh_token.is_empty() {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(t!("ui.settings.account.signed_in_as", email = a.email))
                                    .color(Color32::from_rgb(0x2E, 0x9E, 0x5B)),
                            );
                            if ui.small_button(t!("ui.settings.account.sign_out")).clicked() {
                                a.oauth_refresh_token.clear();
                                self.store.account.oauth_refresh_token.clear();
                                a.oauth_scopes.clear();
                                self.store.account.oauth_scopes.clear();
                                a.google_hd = None;
                                self.store.account.google_hd = None;
                            }
                        });
                    } else {
                        ui.horizontal(|ui| {
                            let btn = egui::Button::new(RichText::new(t!("ui.settings.account.sign_in_google")).color(TEXT()))
                                .fill(BG())
                                .stroke(Stroke::new(1.0, BORDER()))
                                .min_size(Vec2::new(0.0, 30.0));
                            if ui.add_enabled(!signing_in && self.sig_edit.is_none(), btn).clicked() {
                                start_sign_in = true;
                            }
                            if signing_in {
                                ui.spinner();
                                ui.label(RichText::new(t!("ui.settings.account.finish_signin")).color(MUTED()));
                            }
                        });
                    }
                    if let Some(e) = &sign_in_error {
                        ui.colored_label(FLAG, e);
                    }
                    if show_setup && a.oauth_client_id.trim().is_empty() {
                        ui.add_space(6.0);
                        Frame::new()
                            .fill(SURFACE())
                            .stroke(Stroke::new(1.0, BORDER()))
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::same(10))
                            .show(ui, |ui| {
                                ui.label(RichText::new(t!("ui.settings.account.setup_title")).font(semibold(14.0)));
                                ui.label(
                                    RichText::new(t!("ui.settings.account.setup_why"))
                                    .small()
                                    .color(MUTED()),
                                );
                                ui.add_space(4.0);
                                let steps: [(std::borrow::Cow<str>, &str); 4] = [
                                    (t!("ui.settings.account.step1"), "https://console.cloud.google.com/projectcreate"),
                                    (t!("ui.settings.account.step2"), "https://console.cloud.google.com/apis/library/gmail.googleapis.com"),
                                    (t!("ui.settings.account.step3"), "https://console.cloud.google.com/auth/audience"),
                                    (t!("ui.settings.account.step4"), "https://console.cloud.google.com/auth/clients"),
                                ];
                                for (label, url) in steps {
                                    ui.horizontal(|ui| {
                                        ui.label(RichText::new(label).small());
                                        if ui.small_button(t!("ui.settings.account.open")).clicked() {
                                            crate::oauth::open_url(url);
                                        }
                                    });
                                }
                                ui.label(
                                    RichText::new(t!("ui.settings.account.step5"))
                                        .small(),
                                );
                                ui.add_space(4.0);
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new(t!("ui.settings.account.without_setup")).small().color(MUTED()));
                                    if ui.link(RichText::new(t!("ui.settings.account.use_app_password")).small()).clicked() {
                                        a.use_oauth = false;
                                        crate::oauth::open_url("https://myaccount.google.com/apppasswords");
                                    }
                                });
                            });
                    }
                    egui::CollapsingHeader::new(t!("ui.settings.account.advanced"))
                        .id_salt("oauth-advanced")
                        .show(ui, |ui| {
                            egui::Grid::new("accgrid-oauth").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                                ui.label(RichText::new("Client ID").small());
                                ui.add(
                                    egui::TextEdit::singleline(&mut a.oauth_client_id)
                                        .hint_text("….apps.googleusercontent.com")
                                        .desired_width(280.0),
                                );
                                ui.end_row();
                                ui.label(RichText::new("Client secret").small());
                                ui.add(
                                    egui::TextEdit::singleline(&mut a.oauth_client_secret)
                                        .password(true)
                                        .hint_text("GOCSPX-…")
                                        .desired_width(280.0),
                                );
                                ui.end_row();
                            });
                        });
                } else {
                    egui::Grid::new("accgrid-pass").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                        ui.label(t!("ui.settings.account.password"));
                        ui.add(
                            egui::TextEdit::singleline(&mut a.password)
                                .password(true)
                                .hint_text(t!("ui.settings.account.password_hint"))
                                .desired_width(300.0),
                        );
                        ui.end_row();
                    });
                    ui.horizontal(|ui| {
                        ui.label(RichText::new(t!("ui.settings.account.password_stored")).small().color(MUTED()));
                        if a.imap_host == "imap.gmail.com" && ui.link(RichText::new(t!("ui.settings.account.app_password")).small()).clicked() {
                            crate::oauth::open_url("https://myaccount.google.com/apppasswords");
                        }
                    });
                }
                ui.add_space(4.0);
                egui::CollapsingHeader::new(t!("ui.settings.account.servers"))
                    .id_salt("servers")
                    .default_open(!a.use_oauth && a.imap_host.is_empty())
                    .show(ui, |ui| {
                        egui::Grid::new("accgrid-servers").num_columns(2).spacing([12.0, 8.0]).show(ui, |ui| {
                            ui.label(t!("ui.settings.account.imap"));
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut a.imap_host).hint_text("imap.example.com").desired_width(210.0));
                                ui.add(egui::DragValue::new(&mut a.imap_port).range(1..=65535));
                            });
                            ui.end_row();
                            ui.label(t!("ui.settings.account.smtp"));
                            ui.horizontal(|ui| {
                                ui.add(egui::TextEdit::singleline(&mut a.smtp_host).hint_text("smtp.example.com").desired_width(210.0));
                                ui.add(egui::DragValue::new(&mut a.smtp_port).range(1..=65535));
                            });
                            ui.end_row();
                            ui.label(t!("ui.settings.account.login"));
                            ui.add(egui::TextEdit::singleline(&mut a.username).hint_text(t!("ui.settings.account.login_hint")).desired_width(290.0));
                            ui.end_row();
                        });
                    });
                ui.add_space(8.0);
                ui.separator();
                ui.label(RichText::new(t!("ui.settings.account.signature")).strong());

                if !draft.email.trim().eq_ignore_ascii_case(self.store.account.email.trim()) {
                    self.sig_panel = None;
                    ui.small(t!("ui.settings.account.signature_save_first"));
                } else {
                let a = &mut self.store.account;
                if composing { ui.small(t!("ui.settings.account.signature_busy")); }
                let was_editing = self.sig_edit.is_some();
                let was_on = a.signature_on;
                let changed = ui.add_enabled_ui(!signing_in && !start_sign_in, |ui| {
                    signature_editor(ui, a, &mut self.sig_edit, &mut self.sig_panel, self.main_hwnd)
                }).inner;
                self.save_now |= changed || was_on != a.signature_on;
                if changed {
                    self.sig_rx = None;
                    self.sig_notice = None;
                }
                if self.sig_edit.is_none() {
                    let google = a.use_oauth;
                    let label = if google { t!("ui.settings.account.signature_google") } else { t!("ui.settings.account.signature_refresh") };
                    if ui.add_enabled(self.sig_rx.is_none() && (!google || crate::google::ready(a)), egui::Button::new(label)).clicked() {
                        refresh_signature = true;
                    }
                    let note = if !a.signature_auto { t!("ui.settings.account.signature_manual") }
                        else if google && !crate::google::ready(a) { t!("ui.settings.account.signature_login") }
                        else if google { t!("ui.settings.account.signature_note") }
                        else { t!("ui.settings.account.signature_refresh_hint") };
                    ui.label(RichText::new(note).small().color(MUTED()));
                    if self.sig_rx.is_some() { ui.spinner(); }
                    else { signature_notice(ui, self.sig_notice); }
                    if crate::signature::present(a) {
                        let preview = ui.scope(|ui| {
                            let a = &self.store.account;
                            if a.signature_html.is_empty() || !SignaturePanel::show(ui, self.main_hwnd, &mut self.sig_panel, &a.signature_html, &a.signature_images, false) {
                                if a.signature_html.is_empty() { self.sig_panel = None; }
                                self.signature_preview(ui, 0);
                            }
                        });
                        if (was_editing && changed) || (self.shot.is_some() && std::env::var("POCZTA_START").as_deref() == Ok("account-signature")) {
                            preview.response.scroll_to_me_animation(Some(Align::Center), egui::style::ScrollAnimation::none());
                        }
                    } else {
                        self.sig_panel = None;
                        ui.label(t!("ui.settings.account.signature_none"));
                    }
                }
                }
                if crate::google::ready(&self.store.account) {
                    ui.add_space(8.0);
                    ui.separator();
                    // the rules have a panel of their own (also in the menu ☰)
                    if ui.button(t!("mail.rules.open_panel")).clicked() {
                        self.rules_open = true;
                    }
                }
                ui.add_space(8.0);
                ui.separator();
                // the footer as in Windows dialogs: on the right, the main action first
                ui.allocate_ui_with_layout(Vec2::new(ui.available_width(), 32.0), Layout::right_to_left(Align::Center), |ui| {
                    let saving = self.sig_edit.as_ref().is_some_and(|e| e.saving.is_some());
                    if ui.add_enabled(!saving, egui::Button::new(t!("ui.settings.account.close")).min_size(Vec2::new(0.0, 30.0))).clicked() {
                        self.account_open = false;
                    }
                    if ui.add_enabled(self.sig_edit.is_none(), egui::Button::new(RichText::new(t!("ui.settings.account.save_check")).color(Color32::WHITE)).fill(ACCENT()).min_size(Vec2::new(0.0, 30.0))).clicked() {
                        save_and_check = true;
                    }
                });
            });
        if !open && !self.sig_edit.as_ref().is_some_and(|e| e.saving.is_some()) {
            self.account_open = false;
            self.save_now = true;
        }
        if !self.account_open { self.sig_edit = None; }
        if !self.account_open || save_and_check || start_sign_in || refresh_signature {
            self.commit_account_edit(draft);
        } else {
            self.account_edit = Some(draft);
        }
        if refresh_signature {
            self.sig_rx = Some(self.signature_request(0, &self.store.account, true));
            self.sig_notice = None;
        }
        // While the one-time setup is shown, keep looking for Google's downloaded file.
        let now = ctx.input(|i| i.time);
        if self.sig_edit.is_none() && self.oauth_setup && self.store.account.oauth_client_id.trim().is_empty() && now - self.last_scan > 2.0 {
            self.last_scan = now;
            if self.find_google_client() {
                if let Some(edit) = &mut self.account_edit {
                    edit.oauth_client_id.clone_from(&self.store.account.oauth_client_id);
                    edit.oauth_client_secret.clone_from(&self.store.account.oauth_client_secret);
                }
                self.oauth_setup = false;
                start_sign_in = true;
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(2));
        }
        if start_sign_in {
            if self.store.account.oauth_client_id.trim().is_empty() && !self.find_google_client() {
                // Nothing set up yet: show the short one-time setup instead of an error.
                self.oauth_setup = true;
            } else {
                self.signing_in = true;
                self.sign_in_error = None;
                let a = &self.store.account;
                net::google_sign_in(a.oauth_client_id.clone(), a.oauth_client_secret.clone(), self.tx.clone(), self.ctx.clone());
                self.set_status(t!("ui.settings.opening_google"));
            }
        }
        if save_and_check {
            self.sig_edit = None;
            self.account_open = false;
            self.save_now = true;
            self.send_receive();
        }
    }
}
