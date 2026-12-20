use super::*;
use crate::model::Account;

#[path = "compose_features.rs"]
mod features;

#[derive(Default)]
struct TemplateForm {
    owner: String,
    search: String,
    edit: Option<(usize, crate::model::MailTemplate)>,
    name: String,
    subject: String,
    body: String,
    this_account: bool,
}

#[derive(Clone, Default, PartialEq, Eq)]
struct CheckedMessage {
    to: String,
    cc: String,
    subject: String,
    body: String,
    html: Option<String>,
    sender: String,
    schedule: Option<NaiveDateTime>,
    files: Vec<String>,
    images: Vec<(String, String)>,
    signature: Option<(String, Vec<(String, String)>)>,
    domains: String,
}

struct CheckedFiles {
    original: Vec<String>,
    copies: Vec<String>,
    for_send: bool,
}

struct PreparedHtml {
    body: String,
    inline: Vec<(String, String)>,
    path: String,
    native_source: Option<crate::model::NativeDraft>,
}

type HtmlJob = std::sync::mpsc::Receiver<(&'static str, std::io::Result<PreparedHtml>)>;

fn approval_matches(checked: Option<&CheckedMessage>, current: &CheckedMessage) -> bool {
    checked == Some(current)
}

#[derive(PartialEq, Eq)]
struct PendingEnvelope {
    to: String,
    cc: String,
    subject: String,
    attachments: Vec<String>,
}

fn keep_pending_envelope(before: Option<PendingEnvelope>, current: impl FnOnce() -> PendingEnvelope, editing: bool) -> bool {
    before.is_none_or(|before| !editing && before == current())
}

fn completed_action(pending: &mut Option<(&'static str, u64)>, answered: Option<u64>) -> Option<&'static str> {
    if pending.is_some_and(|(_, seq)| answered.is_some_and(|answered| answered >= seq)) {
        return pending.take().map(|(action, _)| action);
    }
    None
}

pub(super) struct Compose {
    pub(super) key: u64,
    pub(super) draft_id: Option<u64>,
    pub(super) to: String,
    pub(super) cc: String,
    pub(super) show_cc: bool,
    pub(super) subject: String,
    pub(super) body: String,
    pub(super) error: Option<String>,
    pub(super) schedule: Option<chrono::NaiveDateTime>,
    pub(super) snapshot: Option<super::outbox::Snapshot>,
    preparing_html: Option<HtmlJob>,
    schedule_input: Option<String>,
    templates: Option<TemplateForm>,
    inserting_template: bool,
    send_warnings: Vec<std::borrow::Cow<'static, str>>,
    checked_message: Option<CheckedMessage>,
    prepared_files: Option<CheckedFiles>,
    reply_headers: Option<(String, String)>,
    draft_version: Option<NaiveDateTime>,
    /// The message being answered or forwarded, shown under the editor and appended when sending.
    pub(super) original: Option<Original>,
    pub(super) show_original: bool,
    pub(super) focused: bool,
    /// add the signature when sending
    pub(super) signature: bool,
    keep_signature: bool,
    signature_edited: bool,
    sender_email: String,
    sender_submission: String,
    start_submission: String,
    pub(super) switching_sender: Option<(u32, String, String)>,
    /// pictures pasted or dropped into the text: (content id, file)
    pub(super) images: Vec<(String, String)>,
    /// showing the message as it will look instead of the editor
    pub(super) preview: bool,
    /// the formatted writing field (Edge engine): its starting page, the field once placed in
    /// the window, and what it holds now (formatted, plain)
    pub(super) page: Option<String>,
    pub(super) web: Option<crate::compose_view::ComposeView>,
    pub(super) web_failed: bool,
    pub(super) web_html: Option<String>,
    /// changed by the person since it opened
    pub(super) web_edited: bool,
    pub(super) web_tries: u32,
    /// send / save / close waiting for the field's last content: (what, question to wait for)
    pub(super) pending: Option<(&'static str, u64)>,
    /// „Popraw z AI” on its way: the corrected text comes back here
    pub(super) ai: Option<std::sync::mpsc::Receiver<Result<String, String>>>,
    /// files attached to the message
    pub(super) files: Vec<String>,
    /// the window for choosing files is open: the chosen files come back here
    pub(super) picking: Option<std::sync::mpsc::Receiver<Vec<String>>>,
    /// files are being dragged over the window
    pub(super) drag_over: bool,
    /// what the window started with (to tell whether anything was written)
    pub(super) start_html: Option<String>,
    pub(super) start_body: String,
    pub(super) start_subject: String,
    pub(super) start_files: Vec<String>,
    start_to: String,
    start_cc: String,
    pub(super) start_account: u32,
    pub(super) start_signature: bool,
    /// closing with something written: asking "zachować jako szkic?"
    pub(super) ask_close: bool,
    /// a picture of the writing field, taken when an address box is chosen: shown in the field's
    /// place while the list of suggestions lies over it (the text below never disappears)
    pub(super) under_shot: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    pub(super) under_tex: Option<egui::TextureHandle>,
    pub(super) under_asked: bool,
    /// the writing field was clicked (it keeps the keyboard until a field above is chosen)
    pub(super) editor_clicked: bool,
    /// since when the writing field has had the keyboard while a field above is chosen
    pub(super) kb_stray: Option<std::time::Instant>,
    /// (test log: the chosen field last frame)
    pub(super) focus_seen: Option<egui::Id>,
    /// the Windows window of this message window (found once)
    pub(super) hwnd: Option<isize>,
    /// the text was clicked while hidden under the list: it gets the keyboard once shown
    pub(super) focus_editor: bool,
    /// where the writing field is (last drawn)
    pub(super) editor_rect: Option<Rect>,
    /// the mail account it is sent from (0: the main one)
    pub(super) account: u32,
    /// a picture of the writing field, shown under the question (so nothing disappears)
    pub(super) shot: Arc<std::sync::Mutex<Option<Vec<u8>>>>,
    pub(super) shot_tex: Option<egui::TextureHandle>,
}

#[derive(Clone)]
pub(super) struct Original {
    saved_quote: bool,
    pub(super) id: u64,
    pub(super) forward: bool,
    pub(super) from_name: String,
    pub(super) from_addr: String,
    pub(super) to: String,
    pub(super) cc: String,
    pub(super) date: NaiveDateTime,
    pub(super) subject: String,
    pub(super) body: String,
    pub(super) attachments: Vec<String>,
    /// the formatted version and its pictures, for quoting it as it looked
    pub(super) html_path: String,
    pub(super) inline: Vec<(String, String)>,
    /// its attached files on disk (sent along when forwarding)
    pub(super) files: Vec<String>,
}

impl Original {
    pub(super) fn from(m: &Message, forward: bool) -> Self {
        Self {
            saved_quote: false,
            id: m.id,
            html_path: m.html_path.clone(),
            // Legacy parsers also collected images from attached messages.
            inline: if m.wire_id.is_none() && m.attachments.iter().chain(&m.attachment_files)
                .any(|name| name.to_ascii_lowercase().ends_with(".eml")) {
                Vec::new()
            } else { m.inline.clone() },
            forward,
            from_name: m.from_name.clone(),
            from_addr: m.from_addr.clone(),
            to: m.to.clone(),
            cc: m.cc.clone(),
            date: m.date,
            subject: m.subject.clone(),
            body: m.body.clone(),
            attachments: m.attachments.clone(),
            files: m.attachment_files.clone(),
        }
    }

    pub(super) fn title(&self) -> String {
        let title = if self.forward { t!("compose.original.forwarded") } else { t!("compose.original.original") };
        title.into_owned()
    }

    /// Date and time as written in the quote header (the date in the interface language).
    fn stamp(&self, seconds: bool) -> String {
        format!("{} {}", i18n::date(self.date.date()), self.date.format(if seconds { "%H:%M:%S" } else { "%H:%M" }))
    }

    /// The quoted message as it looked (its formatted text under a short header), for the
    /// formatted part of the reply; None when it has no formatted version.
    pub(super) fn as_html(&self) -> Option<String> {
        if self.html_path.is_empty() {
            return None;
        }
        let page = std::fs::read_to_string(&self.html_path).ok()?;
        if self.saved_quote { return Some(page); }
        let lower = page.to_ascii_lowercase();
        let inner = match (lower.find("<body"), lower.rfind("</body>")) {
            (Some(b), Some(e)) if b < e => {
                let start = lower[b..].find('>').map(|i| b + i + 1).unwrap_or(b);
                &page[start..e]
            }
            _ => page.as_str(),
        };
        let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;");
        let head = format!(
            "<div style=\"font-family:Arial,sans-serif;font-size:13px;color:#555\">------ {} ------<br>{} \"{}\" &lt;{}&gt;<br>{} {}<br>{} {}<br>{} {}</div><br>",
            self.title(),
            t!("compose.original.sender"),
            esc(&self.from_name),
            esc(&self.from_addr),
            t!("compose.original.to"),
            esc(&self.to),
            t!("compose.original.date"),
            self.stamp(true),
            t!("compose.original.subject"),
            esc(&self.subject)
        );
        let body = if self.forward {
            format!("<div class=\"pz-quote\">{inner}</div>")
        } else {
            format!("<blockquote style=\"margin:0 0 0 6px;padding-left:10px;border-left:2px solid #ccc\">{inner}</blockquote>")
        };
        Some(format!("{head}{body}"))
    }

    /// Text added below the reply when it is sent or saved.
    pub(super) fn as_text(&self) -> String {
        if self.saved_quote { return self.body.clone(); }
        let mut s = format!(
            "\n\n------ {} ------\n{} \"{}\" <{}>\n{} {}\n{} {}\n{} {}\n\n",
            self.title(),
            t!("compose.original.sender"),
            self.from_name,
            self.from_addr,
            t!("compose.original.to"),
            self.to,
            t!("compose.original.date"),
            self.stamp(true),
            t!("compose.original.subject"),
            self.subject
        );
        for l in self.body.lines() {
            if !self.forward {
                s.push_str("> ");
            }
            s.push_str(l);
            s.push('\n');
        }
        s
    }
}

impl Compose {
    pub(super) fn preparing_send_or_save(&self) -> bool {
        self.snapshot.is_some() || self.preparing_html.is_some() || self.pending.is_some()
    }

    pub(super) fn awaiting_send_confirmation(&self) -> bool {
        !self.send_warnings.is_empty()
    }

    fn clear_send_approval(&mut self) {
        self.checked_message = None;
        self.prepared_files = None;
        self.send_warnings.clear();
    }

    fn pending_envelope(&self) -> PendingEnvelope {
        PendingEnvelope { to: self.to.clone(), cc: self.cc.clone(), subject: self.subject.clone(), attachments: self.files.clone() }
    }

    fn checked_message(&self, sender: &Account, domains: &str) -> CheckedMessage {
        CheckedMessage {
            to: self.to.clone(),
            cc: self.cc.clone(),
            subject: self.subject.clone(),
            body: self.body.clone(),
            html: self.web_html.clone(),
            sender: crate::net::submission_id(sender),
            schedule: self.schedule,
            files: self.files.clone(),
            images: self.images.clone(),
            signature: self.signature.then(|| (format!("{}\0{}", sender.signature_html, sender.signature_text), sender.signature_images.clone())),
            domains: domains.to_owned(),
        }
    }

    fn check_send(&self, domains: &str) -> Vec<std::borrow::Cow<'static, str>> {
        let mut warnings = Vec::new();
        let mut recipients = crate::net::recipient_mailboxes(&self.to).unwrap_or_default();
        recipients.extend(crate::net::recipient_mailboxes(&self.cc).unwrap_or_default());
        if self.subject.trim().is_empty() && self.original.is_none() {
            warnings.push(t!("compose.safety.subject"));
        }
        let own = features::own_text(&self.body, self.web_html.as_deref());
        if self.files.is_empty() && features::mentions_attachment(&own) {
            warnings.push(t!("compose.safety.attachment"));
        }
        if recipients.len() >= 10 {
            warnings.push(t!("compose.safety.many_people", count = recipients.len()));
        }
        if features::may_reveal_bcc(self.reply_headers.as_ref(), &self.sender_email, recipients.len()) {
            warnings.push(t!("compose.safety.bcc"));
        }
        let domains: Vec<_> = domains.split([',', ';', ' ', '\n']).map(str::trim).filter(|s| !s.is_empty()).collect();
        if !domains.is_empty() && recipients.iter().any(|recipient| {
            !domains.iter().any(|allowed| recipient.email.domain().eq_ignore_ascii_case(allowed))
        }) {
            warnings.push(t!("compose.safety.external"));
        }
        if features::unresolved(&own) || features::unresolved(&self.subject) {
            warnings.push(t!("compose.safety.placeholder"));
        }
        warnings
    }

    fn insert_template(&mut self, subject: &str, body: &str, sender: &Account) {
        let (name, email) = features::first_recipient(&self.to);
        let date = i18n::date(Local::now().date_naive());
        let values = features::Variables { name: &name, email: &email, my_name: &sender.display_name, date: &date };
        let text = features::expand(body, &values);
        let subject = features::expand(subject, &values);
        if let Some(web) = self.web.as_ref().filter(|_| !text.is_empty()) {
            self.inserting_template = web.insert_template(&crate::signature::text_to_html(&text), subject);
            if !self.inserting_template {
                self.error = Some(t!("compose.error.editor_unavailable").into_owned());
            }
            return;
        }
        if self.subject.trim().is_empty() { self.subject = subject; }
        if !text.is_empty() {
            let separator = if self.body.is_empty() || self.body.ends_with('\n') { "" } else { "\n" };
            self.body.push_str(&format!("{separator}{text}"));
        }
    }
}

impl MailApp {
    fn compose_templates(&mut self, ctx: &egui::Context, c: &mut Compose, sender: &Account, form: &mut TemplateForm) -> bool {
        let mut close = false;
        let can_save = !self.read_only && self.db.is_some() && self.loading.is_none() && !self.queue_save_error;
        let owner = net::account_id(sender);
        if form.owner != owner {
            *form = TemplateForm { owner: owner.clone(), ..Default::default() };
        }
        let modal = egui::Modal::new(id(("compose-templates", c.key))).show(ctx, |ui| {
            ui.set_width((ctx.content_rect().width() - 48.0).clamp(200.0, 355.0));
            ui.set_max_height((ctx.content_rect().height() - 48.0).max(180.0));
            ui.heading(t!("compose.templates.label"));
            if !can_save && self.shot.is_none() {
                ui.small(t!("compose.templates.unavailable"));
            }
            egui::ScrollArea::vertical().max_height((ctx.content_rect().height() - 90.0).max(140.0)).show(ui, |ui| {
                if form.edit.as_ref().is_some_and(|(idx, original)| self.store.compose_templates.get(*idx) != Some(original)) {
                    form.edit = None;
                }
                ui.add(egui::TextEdit::singleline(&mut form.search).hint_text(t!("compose.templates.search")));
                let query = form.search.trim().to_lowercase();
                let mut selected = None;
                egui::ScrollArea::vertical().id_salt("template-list").max_height(105.0).show(ui, |ui| {
                    for (idx, (name, subject, body, account)) in self.store.compose_templates.iter().enumerate() {
                        if account.as_ref().is_some_and(|a| *a != owner)
                            || (!query.is_empty() && !name.to_lowercase().contains(&query))
                        {
                            continue;
                        }
                        ui.push_id(idx, |ui| {
                            ui.horizontal(|ui| {
                                if ui.button(t!("compose.templates.edit")).clicked() {
                                    selected = Some(idx);
                                }
                                let ready = c.ai.is_none() && !c.inserting_template && c.pending.is_none()
                                    && (c.page.is_none() || c.web_failed || c.web_html.is_some() || ctx.embed_viewports());
                                if ui.add_enabled(ready, egui::Button::new(name)).on_hover_text(t!("compose.templates.insert")).clicked() {
                                    c.insert_template(subject, body, sender);
                                    close = true;
                                }
                            });
                        });
                    }
                });
                if let Some(idx) = selected {
                    let (name, subject, body, account) = &self.store.compose_templates[idx];
                    form.edit = Some((idx, self.store.compose_templates[idx].clone()));
                    form.name.clone_from(name);
                    form.subject.clone_from(subject);
                    form.body.clone_from(body);
                    form.this_account = account.is_some();
                }
                ui.separator();
                ui.label(t!("compose.templates.name"));
                ui.text_edit_singleline(&mut form.name);
                ui.label(t!("compose.window.subject"));
                ui.text_edit_singleline(&mut form.subject);
                ui.label(t!("compose.templates.body"));
                ui.add(egui::TextEdit::multiline(&mut form.body).desired_rows(3));
                ui.small("{first_name} · {name} · {email} · {my_name} · {date}");
                ui.checkbox(&mut form.this_account, t!("compose.templates.this_account"));
                ui.horizontal_wrapped(|ui| {
                    if ui.add_enabled(can_save && !form.name.trim().is_empty() && (!form.subject.trim().is_empty() || !form.body.trim().is_empty()), egui::Button::new(t!("compose.templates.save"))).clicked() {
                        let entry = (
                            form.name.trim().to_owned(),
                            form.subject.clone(),
                            form.body.clone(),
                            form.this_account.then(|| owner.clone()),
                        );
                        if let Some((idx, _)) = form.edit.as_ref() {
                            self.store.compose_templates[*idx] = entry;
                        } else {
                            self.store.compose_templates.push(entry);
                        }
                        *form = TemplateForm::default();
                        self.save_now = true;
                    }
                    if let Some((idx, _)) = form.edit.as_ref() {
                        if ui.add_enabled(can_save, egui::Button::new(t!("compose.templates.delete"))).clicked() {
                            self.store.compose_templates.remove(*idx);
                            self.save_now = true;
                            *form = TemplateForm::default();
                        }
                        if ui.button(t!("compose.templates.new")).clicked() {
                            *form = TemplateForm::default();
                        }
                    }
                    close |= ui.button(t!("compose.ask.back")).clicked();
                });
                ui.separator();
                ui.label(t!("compose.safety.domains"));
                if ui.add_enabled(can_save, egui::TextEdit::singleline(&mut self.store.compose_domains).hint_text("example.com, example.pl")).lost_focus() {
                    self.save_now = true;
                }
            });
        });
        !close && !modal.should_close()
    }

    /// Gmail settings are authoritative, including an explicitly empty signature.
    pub(super) fn check_signature(&mut self) {
        if let Some(rx) = &self.sig_rx {
            if let Ok(reply) = rx.try_recv() {
                self.sig_rx = None;
                let a = &mut self.store.account;
                if !reply.matches(a) {
                    self.sig_seen = None;
                } else if a.signature_auto || reply.manual {
                    self.sig_notice = reply.notice();
                    if let Some(f) = reply.result {
                        if !a.signature_auto || a.signature_source != reply.source || (!crate::signature::present(a) && !f.html.is_empty())
                            || a.signature_text != f.text || a.signature_html != f.html || a.signature_images != f.images {
                            f.apply(a);
                            a.signature_source = reply.source;
                            a.signature_auto = true;
                            self.save_now = true;
                        }
                    }
                }
            }
            return;
        }
        // Account fields are edited in place. Never query Google with a half-typed address.
        if self.loading.is_some() || !self.store.account.signature_auto || ((self.account_open || self.shot.is_some()) && std::env::var("POCZTA_SIG_TEST").is_err()) {
            return;
        }
        let google = crate::google::ready(&self.store.account);
        if self.store.account.use_oauth && !google { return }
        let n = if google { 0 } else { self.counts().folder_count.get(&Folder::Sent).copied().unwrap_or(0) };
        if self.sig_seen == Some((google, n)) { return }
        if !google && n == 0 {
            self.sig_seen = Some((false, 0));
            return;
        }
        self.sig_seen = Some((google, n));
        self.sig_google_at = self.clock();
        self.sig_rx = Some(self.signature_request(0, &self.store.account, false));
    }

    pub(super) fn signature_request(&self, index: u32, a: &crate::model::Account, manual: bool) -> Receiver<crate::signature::Refresh> {
        use crate::signature::{Found, Refresh};
        let google = a.use_oauth;
        let online = self.shot.is_none() && !crate::unseen() && std::env::var("POCZTA_OFFLINE").is_err();
        let account = net::account_id(a);
        let snapshot = a.clone();
        // Aliases share a Sent folder but may use unrelated signatures.
        let newest_first = |a: &(NaiveDateTime, usize), b: &(NaiveDateTime, usize)| b.0.cmp(&a.0).then(a.1.cmp(&b.1));
        let mut recent: Vec<(NaiveDateTime, usize)> = if google {
            vec![]
        } else {
            self.store.messages.iter().enumerate()
                .filter(|(_, m)| m.folder == Folder::Sent && m.account == index && m.from_addr.trim().eq_ignore_ascii_case(a.email.trim()))
                .map(|(i, m)| (m.date, i)).collect()
        };
        if recent.len() > 40 {
            recent.select_nth_unstable_by(39, newest_first);
            recent.truncate(40);
        }
        recent.sort_unstable_by(newest_first);
        let sent: Vec<Message> = recent.iter().map(|&(_, i)| self.store.messages[i].clone()).collect();
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            crate::diag::background_thread();
            let (result, complete, source) = std::panic::catch_unwind(|| {
                let raw = if google {
                    if !online || !crate::google::ready(&snapshot) { return (None, false, None) }
                    crate::google::signature(&snapshot).map(Found::gmail)
                } else {
                    crate::signature::detect(&sent)
                };
                let Some(raw) = raw else { return (None, false, None) };
                let (found, source, complete) = raw.refresh(&snapshot, manual, |url| {
                    if online { crate::signature::download(url, google) } else { None }
                });
                (Some(found), complete, Some(source))
            }).unwrap_or_default();
            let _ = tx.send(Refresh { account, google, manual, result, complete, source });
            ctx.request_repaint();
        });
        rx
    }

    /// The signature as it will be sent: its formatting and graphics, via the email renderer.
    pub(super) fn signature_preview(&mut self, ui: &mut Ui, account: u32) {
        let a = self.account_ref(account);
        self.show_signature(ui, a.signature_html.clone(), a.signature_text.clone(), a.signature_images.clone());
    }

    pub(super) fn show_signature(&mut self, ui: &mut Ui, html: String, text: String, images: Vec<(String, String)>) {
        if html.trim().is_empty() {
            ui.label(RichText::new(text).size(12.5).color(TEXT()));
            return;
        }
        let blocks = match &self.sig_blocks {
            Some((h, b)) if *h == html => b.clone(),
            _ => {
                let b = Arc::new(html::parse(&format!("<html><body><div style=\"color:#222\">{html}</div></body></html>")));
                self.sig_blocks = Some((html, b.clone()));
                b
            }
        };
        let mut m = Message::blank();
        m.inline = images;
        // Imported signatures often specify dark ink and assume a white page.
        egui::Frame::new().fill(Color32::WHITE).inner_margin(6).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            self.render_html(ui, &m, &blocks);
        });
    }

    /// What the formatted writing field starts with: the text (`text_html`, already HTML), the
    /// signature for this sender and the quoted message as it looked, its pictures shown
    /// from their files.
    pub(super) fn start_content(&self, account: u32, text_html: &str, original: Option<&Original>) -> String {
        let sig = crate::signature::for_editor(self.account_ref(account));
        let quote = original.map(|o| {
            let html = (!o.html_path.is_empty())
                .then(|| std::fs::read_to_string(&o.html_path).ok())
                .flatten()
                .map(|h| crate::compose_view::show_cids(&crate::compose_view::body_of(&h), &o.inline));
            let from = if o.from_name.is_empty() { o.from_addr.clone() } else { format!("{} <{}>", o.from_name, o.from_addr) };
            crate::compose_view::quote_html(&o.title(), &from, &o.to, &o.stamp(false), &o.subject, html, &o.body)
        });
        crate::compose_view::start_content(text_html, sig, quote)
    }

    pub(super) fn open_composer(&mut self, to: String, cc: String, subject: String, body: String, draft_id: Option<u64>, original: Option<Original>) {
        let key = self.next_key;
        self.next_key += 1;
        // the account it goes from (a reply: the account the message came to), said just before
        let account = std::mem::take(&mut self.compose_account).min(self.store.extra.len() as u32);
        // the formatted writing field starts with the text, the signature and the quoted message
        // (a draft written there before comes back exactly as it was left)
        // Use the native editor when WebView is unavailable or explicitly disabled.
        let draft = draft_id.and_then(|id| self.msg(id)).filter(|m| m.folder == Folder::Drafts);
        let draft_version = draft.map(|m| m.date);
        let reply_headers = draft_id.and_then(|id| self.store.reply_headers.get(&id).cloned())
            .or_else(|| original.as_ref().filter(|o| !o.forward).and_then(|o| {
                self.store.reply_headers.get(&o.id).cloned().or_else(|| {
                    (!o.from_addr.trim().eq_ignore_ascii_case(self.account_ref(account).email.trim()))
                        .then(|| (o.to.clone(), o.cc.clone()))
                })
            }));
        let native_source = draft_id.and_then(|id| self.store.native_sources.get(&id));
        let mut body = native_source.and_then(|source| source.markup.clone()).unwrap_or(body);
        let original = original.or_else(|| {
            restore_quote(&mut body, native_source?, draft?)
        });
        let formatted_draft = native_source.is_none() && draft.is_some_and(|m| !m.html_path.is_empty() && !m.ai_editable);
        let sender_email = draft.map(|m| m.from_addr.trim()).filter(|s| !s.is_empty())
            .unwrap_or(&self.account_ref(account).email).to_owned();
        let sender_submission = crate::net::submission_id(self.account_ref(account));
        let signature = !formatted_draft && crate::signature::usable(self.account_ref(account))
            && native_source.map_or(self.account_ref(account).signature_on, |source| source.signature);
        let page = if self.mail_view.failed || std::env::var("POCZTA_PLAIN_EDITOR").is_ok() {
            None
        } else { 'web: {
            // WebView unwraps pz-message before signature handling.
            let Ok(draft_html) = saved_editor_html(draft) else {
                self.set_status(t!("compose.error.draft_missing"));
                return;
            };
            let draft_html = draft_html.or_else(|| self.compose_start.clone());
            let content = match draft_html {
                Some(h) => crate::compose_view::body_of(&h),
                None if formatted_draft => plain_editor_content(&body),
                None if native_source.is_some() => {
                    let images = draft.map_or(&[][..], |m| m.inline.as_slice());
                    let html = crate::compose_view::show_cids(&crate::rich::to_html(&body), images);
                    let mut sender = self.account_ref(account).clone();
                    sender.signature_on = signature;
                    let quote = match original.as_ref() {
                        Some(o) if !o.html_path.is_empty() => {
                            let Some(html) = o.as_html() else {
                                self.set_status(t!("compose.error.draft_missing"));
                                break 'web None;
                            };
                            Some(crate::compose_view::show_cids(&crate::compose_view::body_of(&html), &o.inline))
                        }
                        Some(o) => Some(crate::signature::text_to_html(&o.body)),
                        None => None,
                    };
                    crate::compose_view::start_content(&unverified_html(&html), crate::signature::for_editor(&sender), quote)
                }
                None if draft.is_some_and(|m| m.ai) => {
                    // Recreate agent text with the original restricted markup rules.
                    self.start_content(account, &unverified_html(&crate::rich::agent_to_html(&body)), None)
                }
                None if draft.is_some() && !split_native_quote(&body).1.is_empty() => plain_editor_content(&body),
                None => {
                    let text = if body.trim().is_empty() { String::new() } else { crate::signature::text_to_html(&body) };
                    self.start_content(account, &text, original.as_ref())
                }
            };
            Some(crate::compose_view::page(&content))
        }};
        // attached files: those of the draft, or (forwarding) those of the forwarded message
        let files: Vec<String> = match (draft_id.and_then(|id| self.msg(id)), &original) {
            (Some(d), _) if d.folder == Folder::Drafts => d.attachment_files.clone(),
            (_, Some(o)) if o.forward => o.files.clone(),
            _ => vec![],
        };
        self.composers.push(Compose {
            start_html: None,
            start_body: body.clone(),
            start_subject: subject.clone(),
            start_files: files.clone(),
            start_to: to.clone(),
            start_cc: cc.clone(),
            start_account: account,
            start_signature: signature,
            ask_close: false,
            under_shot: Default::default(),
            under_tex: None,
            under_asked: false,
            editor_clicked: false,
            kb_stray: None,
            focus_seen: None,
            hwnd: None,
            focus_editor: false,
            editor_rect: None,
            account,
            shot: Default::default(),
            shot_tex: None,
            key,
            draft_id,
            show_cc: !cc.is_empty(),
            to,
            cc,
            subject,
            body,
            error: None,
            schedule: None,
            snapshot: None,
            preparing_html: None,
            schedule_input: None,
            templates: None,
            inserting_template: false,
            send_warnings: Vec::new(),
            checked_message: None,
            prepared_files: None,
            reply_headers,
            draft_version,
            original,
            show_original: true,
            focused: false,
            keep_signature: self.compose_start.is_some() || formatted_draft,
            signature_edited: false,
            switching_sender: None,
            sender_email,
            start_submission: sender_submission.clone(),
            sender_submission,
            signature,
            images: vec![],
            preview: false,
            page,
            web: None,
            web_failed: false,
            web_html: None,
            web_edited: false,
            web_tries: 0,
            pending: None,
            ai: None,
            files,
            picking: None,
            drag_over: false,
        });
        if let Some(c) = self.composers.last_mut().filter(|_| self.shot.is_some()) {
            match std::env::var("POCZTA_COMPOSE_PANEL").as_deref() {
                Ok("schedule") => c.schedule_input = features::preset(false).map(|d| d.format("%Y-%m-%d %H:%M").to_string()),
                Ok("templates") => c.templates = Some(TemplateForm::default()),
                Ok("warnings") => c.send_warnings = vec![t!("compose.safety.attachment"), t!("compose.safety.external")],
                _ => {}
            }
        }
    }

    pub(super) fn composers_ui(&mut self, ctx: &egui::Context) {
        let mut closed = vec![];
        if !self.composers.is_empty() {
            self.mail_contacts();
        }
        let contacts = self.contacts.clone();
        let acc_name = self.store.account.display_name.clone();
        let _acc_email = self.store.account.email.clone();
        // every account (for "Od:"), the main one first
        let accounts: Vec<String> = (0..=self.store.extra.len() as u32).map(|a| {
            let x = self.account_ref(a);
            format!("{} <{}>", x.display_name, x.email)
        }).collect();
        let main_pos = ctx.input(|inp| inp.viewport().outer_rect).map(|r| r.min);
        // Test option: with POCZTA_START=reply the picture is taken of the reply window.
        let start = std::env::var("POCZTA_START").unwrap_or_default();
        let shoot_compose = self.shot.is_some() && (start == "reply" || start == "suggest");
        // eframe captures only the root viewport. Embed the demo editor to inspect its dialogs.
        if shoot_compose && std::env::var_os("POCZTA_COMPOSE_PANEL").is_some() {
            ctx.set_embed_viewports(true);
        }
        let shot_path = self.shot.clone().unwrap_or_default();
        let shot_frames = self.frames;
        let shot_image = self.shot_image.clone();
        // the windows are taken out while drawn, so the signature can be shown with the email renderer
        let mut composers = std::mem::take(&mut self.composers);
        for (i, c) in composers.iter_mut().enumerate() {
            let mut open = true;
            let title = if c.subject.trim().is_empty() { t!("compose.window.new_message").into_owned() } else { c.subject.clone() };
            let mut outcome: Option<&'static str> = None;
            let mut ai_was_active = c.ai.is_some();
            let mut image_read_failed = false;
            let mut editor_snapshot = None;
            let was_pending = c.pending.is_some();
            let pending_send = c.pending.is_some_and(|(o, _)| matches!(o, "send" | "confirm_send"));
            let envelope = pending_send.then(|| c.pending_envelope());
            let from_acc = self.account_for(c.account);
            let can_send = from_acc.can_connect() && std::env::var_os("POCZTA_OFFLINE").is_none();
            let sender_changed = !c.sender_email.eq_ignore_ascii_case(&from_acc.email)
                || c.error.as_deref() == Some(t!("ui.settings.account.signature_changed_sender").as_ref());
            let has_signature = crate::signature::usable(&from_acc);
            let from_line = format!("{} <{}>", from_acc.display_name, from_acc.email);
            // Each message gets its own frameless window that can be moved anywhere on screen.
            let mut builder = egui::ViewportBuilder::default()
                .with_title(format!("{title}{}", crate::compose_view::marker(c.key)))
                .with_inner_size([680.0, 660.0])
                .with_min_inner_size([420.0, 300.0])
                .with_decorations(false)
                .with_active(!crate::unseen())
                .with_taskbar(!crate::unseen())
                .with_icon(self.icon.clone());
            if let Some(main) = main_pos {
                builder = builder.with_position(main + Vec2::new(380.0 + 30.0 * i as f32, 60.0 + 30.0 * i as f32));
            }
            let shoot_here = shoot_compose && i == 0;
            ctx.show_viewport_immediate(egui::ViewportId::from_hash_of(("compose", c.key)), builder, |root, _class| {
                if c.snapshot.is_some() || c.preparing_html.is_some() {
                    if let Some(web) = &mut c.web {
                        web.place(None);
                    }
                    egui::CentralPanel::default().show(root, |ui| {
                        ui.centered_and_justified(|ui| ui.label(t!("compose.safety.copying")));
                    });
                    return;
                }
                if root.ctx().input(|inp| inp.viewport().close_requested()) {
                    open = false;
                }
                // a click on the window's own part (Do, DW, Temat, buttons) takes the keyboard back
                // from the writing field (Windows leaves it there otherwise: the field looks
                // chosen, but the letters would go into the text)
                if std::env::var("POCZTA_FOCUS_LOG").is_ok() {
                    let evs: Vec<String> = root.ctx().input(|inp| inp.events.iter().filter(|e| !matches!(e, egui::Event::PointerMoved(_))).map(|e| format!("{e:?}").chars().take(60).collect()).collect());
                    if !evs.is_empty() {
                        crate::diag::log(format!("focus test: events {evs:?}"));
                    }
                }
                if std::env::var("POCZTA_FOCUS_LOG").is_ok() && root.ctx().input(|inp| inp.pointer.any_pressed() || !inp.events.is_empty() && inp.events.iter().any(|e| matches!(e, egui::Event::Text(_)))) {
                    let h = crate::compose_view::find_window(&crate::compose_view::marker(c.key)).unwrap_or(0);
                    crate::diag::log(format!("focus test: press/text in message window; marked active: {}, keyboard: {}, field focused: {:?}", root.ctx().input(|inp| inp.focused), focus_state(h), root.ctx().memory(|m| m.focused())));
                }
                // Who has the keyboard: the writing field (a browser view) or the fields above.
                // When it goes into the writing field, it is the person's click when the pointer is
                // over the text (the fields above let go); otherwise the field took it by itself
                // (while being made or loading) and it comes back to the field chosen above.
                // Windows says where the keyboard is: when it is in this window, the window counts
                // as active (it gets no such word when the keyboard comes back to it from the
                // writing field, and a chosen field would then show no frame and no cursor)
                if c.hwnd.is_none() {
                    c.hwnd = crate::compose_view::find_window(&crate::compose_view::marker(c.key));
                }
                if c.hwnd.is_some_and(|h| focus_state(h) == "this window") && !root.ctx().input(|i| i.focused) {
                    root.ctx().input_mut(|i| i.focused = true);
                }
                if std::env::var("POCZTA_FOCUS_LOG").is_ok() {
                    let now_f = root.ctx().memory(|m| m.focused());
                    if now_f != c.focus_seen {
                        let evs: Vec<String> = root.ctx().input(|inp| inp.events.iter().map(|e| format!("{e:?}").chars().take(40).collect()).collect());
                        crate::diag::log(format!("focus test: chosen field {:?} -> {:?}; events {evs:?}; editor clicked {}", c.focus_seen, now_f, c.editor_clicked));
                        c.focus_seen = now_f;
                    }
                }
                // (the writing field's own page says when it was clicked and when it got the
                // keyboard without a click: see Msg::Clicked / Msg::Away)
                if c.web.is_some() {
                    if c.hwnd.is_none() {
                        c.hwnd = crate::compose_view::find_window(&crate::compose_view::marker(c.key));
                    }
                    if root.ctx().input(|inp| inp.pointer.any_pressed()) {
                        // a click on the window's own part: a field above, a button
                        c.editor_clicked = false;
                    }
                    // a field above is chosen, the writing field has the keyboard and was not clicked:
                    // after a moment (its click reports itself first) the keyboard goes back
                    let field = root.ctx().memory(|m| m.focused().is_some());
                    let inside = c.hwnd.is_some_and(|h| focus_state(h) == "inside it");
                    if field && inside && !c.editor_clicked {
                        let now = std::time::Instant::now();
                        let since = *c.kb_stray.get_or_insert(now);
                        if now.duration_since(since).as_millis() > 400 {
                            c.kb_stray = None;
                            if c.hwnd.is_some_and(keyboard_to) {
                                crate::diag::log("message window: the writing field had the keyboard without a click; back to the chosen field");
                            }
                        } else {
                            root.ctx().request_repaint_after(std::time::Duration::from_millis(100));
                        }
                    } else {
                        c.kb_stray = None;
                    }
                }
                if c.web.is_some() && root.ctx().input(|inp| inp.pointer.any_pressed()) {
                    if let Some(h) = crate::compose_view::find_window(&crate::compose_view::marker(c.key)) {
                        let moved = keyboard_to(h);
                        // the window must also know it has the keyboard again, or the chosen field
                        // shows no frame and no cursor (though typing works)
                        if !root.ctx().input(|inp| inp.focused) {
                            let state = focus_state(h);
                            crate::diag::log(format!("message window: clicked while not marked active (keyboard: {state}, taken back: {moved})"));
                            window_keyboard(h);
                            root.ctx().send_viewport_cmd(egui::ViewportCommand::Focus);
                        }
                    }
                }
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG()).inner_margin(Margin { left: 10, right: 4, top: 6, bottom: 10 }))
                    .show(root, |ui| {
                    ui.spacing_mut().item_spacing.y = 6.0;
                    // Line 1 doubles as the title bar: drag to move, double-click to maximize.
                    let bar = Rect::from_min_size(ui.max_rect().min - Vec2::new(10.0, 6.0), Vec2::new(ui.max_rect().width() + 14.0, 44.0));
                    let drag = ui.interact(bar, id(("compose-bar", c.key)), Sense::click_and_drag());
                    if drag.double_clicked() {
                        let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                    } else if drag.drag_started_by(egui::PointerButton::Primary) {
                        ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
                    }
                    // Line 1: send, from, save / discard, window buttons.
                    ui.horizontal(|ui| {
                        if c.switching_sender.is_some() { ui.disable(); }
                        let send_label = if c.schedule.is_some() { t!("compose.schedule.queue") } else { t!("compose.window.send") };
                        let send = ui.add_enabled(c.ai.is_none(),
                            egui::Button::new(RichText::new(send_label).color(Color32::WHITE).size(14.0))
                                .fill(PRIMARY)
                                .min_size(Vec2::new(92.0, 30.0)),
                        );
                        let send = if c.ai.is_some() { send.on_disabled_hover_text(t!("compose.error.wait_ai")) }
                            else if can_send { send } else { send.on_hover_text(t!("compose.window.offline_hint")) };
                        if send.clicked() {
                            outcome = Some("send");
                        }
                        let (r, _) = ui.allocate_exact_size(Vec2::splat(22.0), Sense::hover());
                        avatar(ui.painter(), r.center(), 11.0, if from_acc.display_name.trim().is_empty() { &acc_name } else { &from_acc.display_name });
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            ui.spacing_mut().item_spacing.x = 0.0;
                            let maxed = ui.ctx().input(|inp| inp.viewport().maximized.unwrap_or(false));
                            if window_button(ui, WinButton::Close).on_hover_text(t!("compose.window.close")).clicked() {
                                open = false;
                            }
                            let kind = if maxed { WinButton::Restore } else { WinButton::Maximize };
                            if window_button(ui, kind).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maxed));
                            }
                            if window_button(ui, WinButton::Minimize).on_hover_text(t!("compose.window.minimize")).clicked() {
                                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                            }
                            ui.add_space(10.0);
                            ui.spacing_mut().item_spacing.x = 6.0;
                            if ui.add(egui::Button::new("🗑").frame(false)).on_hover_text(t!("compose.window.discard")).clicked() {
                                outcome = Some("discard");
                            }
                            if ui.add(egui::Button::new("💾").frame(false)).on_hover_text(t!("compose.window.save_draft")).clicked() {
                                outcome = Some("draft");
                            }
                            ui.add_space(8.0);
                            let clip = ui.add_enabled(c.picking.is_none(), egui::Button::new(RichText::new(t!("compose.window.attach")).size(13.5)).frame(false));
                            if clip.on_hover_text(t!("compose.window.attach_tip")).clicked() {
                                let owner = crate::compose_view::find_window(&crate::compose_view::marker(c.key));
                                let (tx, rx) = std::sync::mpsc::channel();
                                let rctx = ui.ctx().clone();
                                std::thread::spawn(move || {
                                    let _ = tx.send(crate::compose_view::pick_files(owner, false));
                                    rctx.request_repaint();
                                });
                                c.picking = Some(rx);
                            }
                            // the sender, in the room left between the buttons (shortened, never under them)
                            ui.add_space(10.0);
                            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                                let room = ui.available_width().max(40.0);
                                if accounts.len() > 1 || sender_changed {
                                    // several accounts: which one it is sent from
                                    let want = text_width(ui, &from_line, FontId::proportional(14.0)) + 34.0;
                                    egui::ComboBox::from_id_salt(("from", c.key))
                                        .width(want.min(room))
                                        .truncate()
                                        .selected_text(RichText::new(&from_line).color(MUTED()))
                                        .show_ui(ui, |ui| {
                                            let ready = c.page.is_none() || c.web_failed || ui.ctx().embed_viewports() || c.web_html.is_some();
                                            if c.keep_signature || c.signature_edited {
                                                ui.label(t!("ui.settings.account.signature_keep"));
                                            }
                                            ui.add_enabled_ui(ready && c.pending.is_none() && c.switching_sender.is_none(), |ui| {
                                                for (k, label) in accounts.iter().enumerate() {
                                                    let selected = k as u32 == c.account && !sender_changed;
                                                    if ui.selectable_label(selected, label).clicked() && !selected {
                                                        if c.error.as_deref() == Some(t!("ui.settings.account.signature_switch_failed").as_ref())
                                                            || c.error.as_deref() == Some(t!("ui.settings.account.signature_changed_sender").as_ref()) {
                                                            c.error = None;
                                                        }
                                                        let a = self.account_ref(k as u32);
                                                        if !c.keep_signature && !c.signature_edited {
                                                            if let Some(web) = &c.web {
                                                                if web.replace_signature(crate::signature::for_editor(a)) {
                                                                    c.switching_sender = Some((k as u32, a.email.clone(), crate::net::submission_id(a)));
                                                                } else {
                                                                    c.error = Some(t!("ui.settings.account.signature_switch_failed").into_owned());
                                                                }
                                                                continue;
                                                            }
                                                            c.signature = a.signature_on && crate::signature::usable(a);
                                                        }
                                                        c.account = k as u32;
                                                        c.sender_email = a.email.clone();
                                                        c.sender_submission = crate::net::submission_id(a);
                                                    }
                                                }
                                            });
                                        })
                                        .response
                                        .on_hover_text(&from_line);
                                } else {
                                    ui.add(egui::Label::new(RichText::new(&from_line).color(MUTED())).truncate());
                                }
                            });
                        });
                    });
                    // Lines 2–3: recipients and subject, each on one line.
                    let label_w = if i18n::is_pl() { 52.0 } else { 60.0 };
                    let field = |ui: &mut Ui, label: &str, text: &mut String, hint: &str, extra: f32| {
                        ui.horizontal(|ui| {
                            ui.add_sized([label_w, 24.0], egui::Label::new(RichText::new(label).color(MUTED())));
                            ui.add(egui::TextEdit::singleline(text).hint_text(hint).desired_width(ui.available_width() - extra));
                        });
                    };
                    ui.horizontal(|ui| {
                        ui.add_sized([label_w, 24.0], egui::Label::new(RichText::new(t!("compose.window.to")).color(MUTED())));
                        let extra = if c.show_cc {
                            0.0
                        } else {
                            text_width(ui, &t!("compose.window.add_cc"), FontId::proportional(13.5)) + ui.spacing().item_spacing.x + 4.0
                        };
                        let w = ui.available_width() - extra;
                        let r = crate::contacts::recipients_field(ui, &mut c.to, &t!("compose.window.type_name"), w, &contacts, ("to", c.key));
                        if start == "suggest" {
                            // test picture: typing in the recipients box
                            c.focused = true;
                            r.request_focus();
                        }
                        if !c.show_cc && ui.link(t!("compose.window.add_cc")).clicked() {
                            c.show_cc = true;
                        }
                    });
                    if c.show_cc {
                        ui.horizontal(|ui| {
                            ui.add_sized([label_w, 24.0], egui::Label::new(RichText::new(t!("compose.window.cc")).color(MUTED())));
                            let w = ui.available_width();
                            crate::contacts::recipients_field(ui, &mut c.cc, "", w, &contacts, ("cc", c.key));
                        });
                    }
                    field(ui, &t!("compose.window.subject"), &mut c.subject, "", 0.0);
                    ui.horizontal_wrapped(|ui| {
                        let shortcut = ui.input_mut(|input| input.consume_key(egui::Modifiers::COMMAND | egui::Modifiers::SHIFT, egui::Key::T));
                        if (ui.button(t!("compose.templates.label")).on_hover_text("Ctrl+Shift+T").clicked() || shortcut)
                            && c.snapshot.is_none() && c.send_warnings.is_empty() && c.schedule_input.is_none() && !c.ask_close
                        {
                            c.templates.get_or_insert_with(TemplateForm::default);
                        }
                        let label = match c.schedule {
                            Some(when) => format!("{} · {} {}", t!("compose.schedule.label"), i18n::date(when.date()), when.format("%H:%M")),
                            None => t!("compose.schedule.label").into_owned(),
                        };
                        if ui.button(label).clicked() {
                            c.pending = None;
                            c.clear_send_approval();
                            outcome = None;
                            c.schedule_input = Some(c.schedule.or_else(|| features::preset(false)).map(|d| d.format("%Y-%m-%d %H:%M").to_string()).unwrap_or_default());
                        }
                        if c.schedule.is_some() {
                            ui.small(t!("compose.schedule.draft_loses_time"));
                        }
                    });
                    if let Some(result) = c.picking.as_ref().map(|rx| rx.try_recv()) {
                        match result {
                            Ok(chosen) => {
                                add_files(&mut c.files, chosen);
                                c.picking = None;
                            }
                            Err(std::sync::mpsc::TryRecvError::Disconnected) => c.picking = None,
                            Err(std::sync::mpsc::TryRecvError::Empty) => (),
                        }
                    }
                    if c.picking.is_some() {
                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(200));
                    }
                    let web_mode = c.page.is_some() && !c.web_failed && !ui.ctx().embed_viewports();
                    let (hovering, dropped) = ui.input(|i| (!i.raw.hovered_files.is_empty(), i.raw.dropped_files.clone()));
                    // dropped on the top of the window: everything attached (on the simple editor,
                    // pictures go into the text there)
                    let dropped: Vec<String> = dropped
                        .iter()
                        .map(|f| f.path().to_string_lossy().into_owned())
                        .filter(|p| web_mode || !crate::compose_view::is_picture(p))
                        .filter(|p| !p.is_empty() && std::path::Path::new(p).is_file())
                        .collect();
                    add_files(&mut c.files, dropped);
                    if hovering || c.drag_over {
                        let r = ui.max_rect();
                        ui.painter().rect_stroke(r.shrink(2.0), CornerRadius::same(8), Stroke::new(2.0, ACCENT()), egui::StrokeKind::Inside);
                    }
                    if !c.files.is_empty() || hovering {
                        let mut remove: Option<usize> = None;
                        ui.horizontal_wrapped(|ui| {
                            ui.add_sized([label_w, 24.0], egui::Label::new(RichText::new(t!("compose.window.files")).color(MUTED())));
                            for (k, f) in c.files.iter().enumerate() {
                                let name = std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                                Frame::new()
                                    .fill(SURFACE())
                                    .stroke(Stroke::new(1.0, BORDER()))
                                    .corner_radius(CornerRadius::same(5))
                                    .inner_margin(Margin { left: 8, right: 4, top: 2, bottom: 2 })
                                    .show(ui, |ui| {
                                        ui.spacing_mut().item_spacing.x = 4.0;
                                        let label = ui.add(egui::Label::new(RichText::new(format!("📎 {name}")).size(13.0).color(TEXT())).sense(Sense::click()));
                                        let preview = c.start_files.contains(f);
                                        let hint = if preview { t!("compose.window.preview_file") } else { t!("compose.window.open_file", path = f) };
                                        if label.on_hover_text(hint).clicked() {
                                            features::open_attachment(f.clone(), preview);
                                        }
                                        if ui.add(egui::Button::new(RichText::new("✕").size(11.0).color(MUTED())).frame(false)).on_hover_text(t!("compose.window.remove_attachment")).clicked() {
                                            remove = Some(k);
                                        }
                                    });
                            }
                            if hovering {
                                ui.label(RichText::new(t!("compose.window.drop_to_attach")).size(13.0).color(ACCENT()));
                            }
                        });
                        if let Some(k) = remove {
                            c.files.remove(k);
                        }
                    }
                    ui.add_space(2.0);
                    let r = ui.available_rect_before_wrap();
                    ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, BORDER()));
                    ui.add_space(4.0);

                    let use_web = c.page.is_some() && !c.web_failed && !ui.ctx().embed_viewports();
                    if use_web {
                        // the formatted writing field fills the rest of the window (a little margin
                        // keeps the window's edges free for resizing)
                        let footer = if c.error.is_some() { 26.0 } else { 0.0 };
                        let avail = ui.available_rect_before_wrap();
                        let rect = Rect::from_min_max(avail.min + Vec2::new(0.0, 2.0), Pos2::new(avail.right() - 4.0, avail.bottom() - footer - 4.0));
                        ui.allocate_rect(rect, Sense::hover());
                        ui.painter().rect_stroke(rect.expand(1.0), CornerRadius::same(4), Stroke::new(1.0, BORDER()), egui::StrokeKind::Outside);
                        if c.web.is_none() {
                            c.web_tries += 1;
                            if let Some(hwnd) = crate::compose_view::find_window(&crate::compose_view::marker(c.key)) {
                                match crate::compose_view::ComposeView::new(hwnd, c.page.as_deref().unwrap_or(""), ui.ctx().clone()) {
                                    Ok(v) => {
                                        // a reply starts in the text, unless a field above is already being typed in
                                        if !c.to.trim().is_empty() && ui.ctx().memory(|m| m.focused().is_none()) {
                                            c.editor_clicked = true;
                                            if !crate::unseen() { v.focus(); } // a test run asks for no focus at all
                                        }
                                        c.web = Some(v);
                                    }
                                    Err(e) => {
                                        let busy = e.contains("800700AA") || e.contains("w użyciu") || e.to_lowercase().contains("in use");
                                        if busy && c.web_tries < 60 {
                                            // the browser part is busy starting another view: try again in a moment
                                            if c.web_tries == 1 {
                                                crate::diag::log(format!("writing field: browser busy, trying again ({e})"));
                                            }
                                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(150));
                                        } else {
                                            crate::diag::log(format!("writing field: formatted editor not available ({e})"));
                                            c.web_failed = true;
                                        }
                                    }
                                }
                            } else if c.web_tries > 120 {
                                crate::diag::log("writing field: message window not found, using the simple editor");
                                c.web_failed = true;
                            } else {
                                ui.ctx().request_repaint_after(std::time::Duration::from_millis(16));
                            }
                        }
                        if let Some(v) = c.web.as_mut() {
                            v.poll(c.pending.is_some());
                            ui.ctx().request_repaint_after(std::time::Duration::from_millis(160));
                            for msg in v.messages() {
                                match msg {
                                    crate::compose_view::Msg::ImageReadFailed => image_read_failed = true,
                                    crate::compose_view::Msg::SnapshotFailed => {
                                        c.ask_close |= c.pending.is_some_and(|(o, _)| o == "closing");
                                        c.pending = None;
                                        c.checked_message = None;
                                        c.prepared_files = None;
                                        c.send_warnings.clear();
                                        outcome = outcome.filter(|o| matches!(*o, "discard" | "close"));
                                        c.error = Some(t!("compose.error.editor_unavailable").into_owned());
                                    }
                                    crate::compose_view::Msg::Snapshot(seq) => editor_snapshot = Some(seq),
                                    crate::compose_view::Msg::InitialHtml(html) => c.start_html = Some(html),
                                    crate::compose_view::Msg::TemplateInserted { subject, ok } => {
                                        c.inserting_template = false;
                                        if ok {
                                            if c.subject.trim().is_empty() { c.subject = subject; }
                                            if let Some((_, seq)) = &mut c.pending { *seq = v.next_question(); }
                                        } else {
                                            c.pending = None;
                                            c.error = Some(t!("compose.error.editor_unavailable").into_owned());
                                        }
                                    }
                                    crate::compose_view::Msg::SignatureReplaced(ok) => {
                                        if let Some((index, email, submission)) = c.switching_sender.take() {
                                            if ok {
                                                let a = self.account_ref(index);
                                                c.signature = a.signature_on && crate::signature::usable(a);
                                                c.account = index;
                                                c.sender_email = email;
                                                c.sender_submission = submission;
                                            } else {
                                                c.error = Some(t!("ui.settings.account.signature_switch_failed").into_owned());
                                            }
                                        }
                                    }
                                    crate::compose_view::Msg::Html { html, text, signature_edited } => {
                                        c.signature_edited = signature_edited;
                                        if std::env::var("POCZTA_ATTACH_TEST").is_ok() && c.files.is_empty() {
                                            // test: two files attached, files being dragged over the field
                                            let dir = std::env::current_dir().unwrap_or_default();
                                            c.files = vec![dir.join("Cargo.toml").to_string_lossy().into_owned(), dir.join("assets").join("poczta.ico").to_string_lossy().into_owned()];
                                            v.run_js("window.pzDrag&&window.pzDrag(true)");
                                        }
                                        if let Ok(how) = std::env::var("POCZTA_AI_TEST") {
                                            use std::sync::atomic::{AtomicBool, Ordering};
                                            static TRIED: AtomicBool = AtomicBool::new(false);
                                            if !TRIED.swap(true, Ordering::Relaxed) {
                                                // a text with mistakes, as if typed, then the menu (or a correction)
                                                v.insert_html("Dzien dobry,<br>prosze zrestartowac komputer i sprawdzic czy drukarka działa. Dedykowany sterownik jest w załączniku.");
                                                v.run_js(if how == "run" {
                                                    "setTimeout(()=>document.querySelector('#pz-aimenu .it[data-s=correct]').click(),300)"
                                                } else {
                                                    "setTimeout(()=>document.getElementById('pz-ai').click(),300)"
                                                });
                                            }
                                            if how == "run" {
                                                crate::diag::log(format!("aitest: {}", text.lines().take(3).collect::<Vec<_>>().join(" | ")));
                                            }
                                        }
                                        if std::env::var("POCZTA_CC_TEST").is_ok() {
                                            use std::sync::atomic::{AtomicBool, Ordering};
                                            static CLICKED: AtomicBool = AtomicBool::new(false);
                                            if !CLICKED.swap(true, Ordering::Relaxed) {
                                                // test: a person's link in the text, the cursor in it, „Dodaj do DW” clicked
                                                v.insert_html("<a href=\"mailto:cc.test@example.com\">&lt;cc.test@example.com&gt;</a>");
                                                v.run_js("setTimeout(()=>{const a=document.querySelector('#pz-ed a[href^=mailto]'),r=document.createRange();r.setStart(a.firstChild,2);r.collapse(true);const s=getSelection();s.removeAllRanges();s.addRange(r);setTimeout(()=>{const b=[...document.querySelectorAll('#pz-a')].pop().querySelector('[data-a=cc]');if(b.offsetParent!==null)b.click();},200);},300)");
                                            }
                                        }
                                        if std::env::var("POCZTA_LINK_TEST").is_ok() {
                                            use std::sync::atomic::{AtomicBool, Ordering};
                                            static PASTED: AtomicBool = AtomicBool::new(false);
                                            if !PASTED.swap(true, Ordering::Relaxed) {
                                                // test: an address pasted as from the clipboard
                                                v.run_js("(()=>{const ed=document.getElementById('pz-ed');ed.focus();const dt=new DataTransfer();dt.setData('text/plain','https://pl.wikipedia.org/wiki/Rust_(j%C4%99zyk_programowania)');ed.dispatchEvent(new ClipboardEvent('paste',{clipboardData:dt,bubbles:true,cancelable:true}))})()");
                                            }
                                            if let Some(i) = html.find("<a ") {
                                                crate::diag::log(format!("linktest: {}", html[i..].chars().take(160).collect::<String>()));
                                            }
                                        }
                                        if std::env::var("POCZTA_AT_TEST").is_ok() {
                                            use std::sync::atomic::{AtomicBool, Ordering};
                                            static TYPED: AtomicBool = AtomicBool::new(false);
                                            if !TYPED.swap(true, Ordering::Relaxed) {
                                                // test: „user” + bold „@ev” opens nothing, nor does pasted „ x @ev”; „@” and Enter
                                                // picks nobody; „@e” open, the cursor back after the first „@” and Enter picks
                                                // nobody; a new „@e”, then „v” and Enter at once (before the narrowed list came)
                                                // picks nobody, Enter once it came picks from it
                                                v.run_js("(()=>{const ed=document.getElementById('pz-ed');ed.focus();const k=x=>ed.dispatchEvent(new KeyboardEvent('keydown',{key:x,bubbles:true,cancelable:true}));const ins=s=>document.execCommand('insertText',false,s);const w=f=>setTimeout(f,400);ins('user');document.execCommand('bold');ins('@ev');w(()=>{document.execCommand('bold');const dt=new DataTransfer();dt.setData('text/plain',' x @ev');ed.dispatchEvent(new ClipboardEvent('paste',{clipboardData:dt,bubbles:true,cancelable:true}));w(()=>{ins(' Hej @');w(()=>{k('Enter');ins(' @e');w(()=>{const s=getSelection(),n=s.anchorNode,o=n.data.indexOf('Hej @')+5;s.collapse(n,o);w(()=>{k('Enter');s.collapse(n,n.data.length);ins(' @e');w(()=>{ins('v');k('Enter');w(()=>k('Enter'));});});});});});});})()");
                                            }
                                            // (the short form, the address and the grey background on the same link)
                                            let tag = html.find(">@Eva L.</a>").and_then(|e| html[..e].rfind("<a ").map(|s| &html[s..e])).filter(|t| t.contains("mailto:eva@example.com"));
                                            crate::diag::log(format!(
                                                "attest: mention link in text {}, as „@First L.” {}, grey tag {}",
                                                html.contains("\">@"),
                                                tag.is_some(),
                                                tag.is_some_and(|t| t.contains("background: rgb(230, 230, 230)"))
                                            ));
                                        }
                                        if std::env::var("POCZTA_MD_TEST").is_ok() {
                                            use std::sync::atomic::{AtomicBool, Ordering};
                                            static TYPED: AtomicBool = AtomicBool::new(false);
                                            if !TYPED.swap(true, Ordering::Relaxed) {
                                                // test: Markdown typed one character at a time (¶ = Enter, ↶ = Ctrl+Z): the text after
                                                // each formatted word plain again; addresses, „it`s … let`” and „\*n*” left as they
                                                // are; Ctrl+Z gives „**u**” back and the next letter goes after it
                                                v.run_js("(()=>{const ed=document.getElementById('pz-ed');ed.focus();const q=[...'a **b** *c* `d` ~~e~~ x_y_z https://x.pl/_ab_ example.org/(_cd_) it`s ok, let` \\\\*n* **u**↶Z¶- f¶¶# g'];const step=()=>{const c=q.shift();if(c===undefined)return;if(c==='¶')document.execCommand('insertParagraph');else if(c==='↶')document.execCommand('undo');else document.execCommand('insertText',false,c);setTimeout(step,40);};step();})()");
                                            }
                                            crate::diag::log(format!(
                                                "mdtest: bold {} italic {} code {} struck {} snake_case {} list {} heading {} marks left {} invisible space sent {} left alone {} undo {}",
                                                html.contains("<strong>b</strong>"),
                                                html.contains("<em>c</em>"),
                                                html.contains("<code>d</code>"),
                                                html.contains("<s>e</s>"),
                                                html.contains("x_y_z"),
                                                html.contains("<li>f"),
                                                html.contains("<h1>g"),
                                                html.replace("**u**Z", "").contains("**") || html.contains("~~"),
                                                html.contains('\u{200b}') || text.contains('\u{200b}'),
                                                html.contains("/_ab_") && html.contains("(_cd_)") && html.contains("let`") && !html.contains("<code>s") && html.contains("\\*n*"),
                                                html.contains("**u**Z")
                                            ));
                                        }
                                        if std::env::var("POCZTA_START").as_deref() == Ok("webreply") {
                                            use std::sync::atomic::{AtomicBool, Ordering};
                                            static FILLED: AtomicBool = AtomicBool::new(false);
                                            if !FILLED.swap(true, Ordering::Relaxed) {
                                                // as if typed / pasted: Markdown from an agent and a screenshot
                                                v.insert_html(&crate::rich::to_html("## Podsumowanie

Wpisy są **gotowe** i *sprawdzone*:
- SPF dla `naturbay.de`
- nowy klucz DKIM"));
                                                let png = std::fs::read("assets/poczta.png").unwrap_or_default();
                                                if let Some((_, file, w)) = crate::rich::store_picture(&png, "png") {
                                                    v.insert_image(&file, w);
                                                }
                                            }
                                            let (h, pics) = crate::compose_view::to_email(&html);
                                            crate::diag::log(format!(
                                                "webtest: {} pictures to send, heading {}, bold {}, signature {}, quote {}",
                                                pics.len(),
                                                h.contains("<h2"),
                                                h.contains("<strong>gotowe"),
                                                h.contains("Nowicki"),
                                                h.contains("pz-quote-head")
                                            ));
                                        }
                                        if std::env::var("POCZTA_FOCUS_LOG").is_ok() && text.contains("XYZQ") {
                                            crate::diag::log("focus test: typed text is in the writing field");
                                        }
                                        if c.web_html.as_ref().is_some_and(|previous| *previous != html) {
                                            c.web_edited = true;
                                        }
                                        c.web_html = Some(html);
                                        c.body = text;
                                    }
                                    crate::compose_view::Msg::Img { data } => {
                                        if let Some((file, w)) = crate::compose_view::save_data_image(&data) {
                                            v.insert_image(&file, w);
                                            if let Some((_, seq)) = &mut c.pending { *seq = v.next_question(); }
                                        } else {
                                            image_read_failed = true;
                                        }
                                    }
                                    crate::compose_view::Msg::Md { text } => {
                                        v.insert_html(&crate::rich::to_html(&text));
                                        if let Some((_, seq)) = &mut c.pending { *seq = v.next_question(); }
                                    }
                                    crate::compose_view::Msg::Templates => {
                                        if c.send_warnings.is_empty() && c.schedule_input.is_none() && !c.ask_close {
                                            c.templates.get_or_insert_with(TemplateForm::default);
                                            if let Some(hwnd) = c.hwnd {
                                                keyboard_to(hwnd);
                                            }
                                        }
                                    }
                                    crate::compose_view::Msg::Title { n, title } => {
                                        v.link_title(n, &title);
                                        if let Some((_, seq)) = &mut c.pending { *seq = v.next_question(); }
                                    }
                                    crate::compose_view::Msg::Cc { addr } => {
                                        add_cc(&c.to, &mut c.cc, &addr, &contacts);
                                        c.show_cc |= !c.cc.is_empty();
                                        if std::env::var("POCZTA_CC_TEST").is_ok() {
                                            crate::diag::log(format!("cctest: in Cc {}", c.cc.contains("cc.test@example.com")));
                                        }
                                    }
                                    crate::compose_view::Msg::At { q } => {
                                        // just „@”: the first ones (the address book's groups, then the people written to most);
                                        // only ones with an address that can be added count towards the six (the search
                                        // stops at the sixth)
                                        let all: Box<dyn Iterator<Item = &crate::contacts::Contact>> =
                                            if q.trim().is_empty() { Box::new(contacts.iter()) } else { Box::new(crate::contacts::matches(&contacts, &q, "")) };
                                        let found: Vec<(&crate::contacts::Contact, String)> =
                                            all.map(|c| (c, c.addrs())).filter(|(_, h)| !h.is_empty()).take(6).collect();
                                        if std::env::var("POCZTA_AT_TEST").is_ok() {
                                            crate::diag::log(format!("attest: @{q:?} of {} -> {} found", contacts.len(), found.len()));
                                        }
                                        v.at_list(&q, &found);
                                    }
                                    crate::compose_view::Msg::To { addr } => {
                                        let test = std::env::var("POCZTA_AT_TEST").is_ok().then(|| c.to.clone());
                                        add_cc(&c.cc, &mut c.to, &addr, &contacts);
                                        if let Some(before) = test {
                                            let n = |to: &str| to.split(',').filter(|p| p.contains('@')).count();
                                            crate::diag::log(format!("attest: Do had {} recipients, has {}", n(&before), n(&c.to)));
                                        }
                                    }
                                    crate::compose_view::Msg::Clicked => {
                                        // the text was clicked: it has the keyboard, the fields above let go
                                        c.editor_clicked = true;
                                        ui.ctx().memory_mut(|m| {
                                            if let Some(f) = m.focused() {
                                                m.surrender_focus(f);
                                            }
                                        });
                                    }
                                    crate::compose_view::Msg::Away => {
                                        // it took the keyboard by itself: back to the window (and the
                                        // field chosen above, which stays chosen)
                                        if !c.editor_clicked {
                                            if let Some(h) = c.hwnd {
                                                if keyboard_to(h) {
                                                    crate::diag::log("message window: keyboard given back by the writing field");
                                                }
                                            }
                                        }
                                    }
                                    crate::compose_view::Msg::Drag(on) => {
                                        c.drag_over = on;
                                        v.run_js(&format!("window.pzDrag&&window.pzDrag({on})"));
                                    }
                                    crate::compose_view::Msg::Dropped(paths) => {
                                        let (pics, other): (Vec<String>, Vec<String>) = paths.into_iter().partition(|p| crate::compose_view::is_picture(p));
                                        for p in pics {
                                            if let Some((_, file, w)) = read_picture(std::path::Path::new(&p)) {
                                                v.insert_image(&file, w);
                                                if let Some((_, seq)) = &mut c.pending { *seq = v.next_question(); }
                                            } else {
                                                image_read_failed = true;
                                            }
                                        }
                                        add_files(&mut c.files, other);
                                    }
                                    crate::compose_view::Msg::Ai { style, html } => {
                                        ai_was_active = true;
                                        if c.pending.is_some_and(|(o, _)| matches!(o, "send" | "confirm_send" | "draft")) {
                                            c.pending = None;
                                            c.error = Some(t!("compose.error.wait_ai").into_owned());
                                        }
                                        c.checked_message = None;
                                        c.prepared_files = None;
                                        c.send_warnings.clear();
                                        // Saved HTML can predate our quote markers or come from another client.
                                        if c.draft_id.is_some() {
                                            v.ai_done(&Err(t!("compose.page.ai_draft_disabled").into_owned()));
                                            continue;
                                        }
                                        if std::env::var_os("POCZTA_OFFLINE").is_some() {
                                            v.ai_done(&Err(t!("compose.error.ai_offline").into_owned()));
                                            continue;
                                        }
                                        crate::ai::remember_style(&style);
                                        let (tx, rx) = std::sync::mpsc::channel();
                                        let ctx = ui.ctx().clone();
                                        std::thread::spawn(move || {
                                            let _ = tx.send(crate::ai::rewrite(&crate::ai::load(), &style, &html));
                                            ctx.request_repaint();
                                        });
                                        c.ai = Some(rx);
                                    }
                                }
                            }
                            if let Some(res) = c.ai.as_ref().and_then(|rx| rx.try_recv().ok()) {
                                if let Err(e) = &res {
                                    crate::diag::log(format!("Popraw z AI: {e}"));
                                }
                                v.ai_done(&res);
                                c.ai = None;
                                if let Some((_, seq)) = &mut c.pending { *seq = v.next_question(); }
                            }
                            // the list of address suggestions opens over the field: the field steps aside
                            if c.ask_close && c.shot_tex.is_none() {
                                let png = c.shot.lock().ok().and_then(|mut g| g.take());
                                if let Some(img) = png.and_then(|p| image::load_from_memory(&p).ok()) {
                                    let img = img.to_rgba8();
                                    let size = [img.width() as usize, img.height() as usize];
                                    c.shot_tex = Some(ui.ctx().load_texture(format!("compose-shot-{}", c.key), egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::LINEAR));
                                }
                            }
                            if let (true, Some(tex)) = (c.ask_close, &c.shot_tex) {
                                ui.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                            }
                            // typing in "Do" / "DW": a picture of the text is taken at once (the
                            // field is still shown), so the list of suggestions can lie over it
                            // (the list of suggestions is a window of its own over the writing field
                            // now: the field never steps aside, nor is it shown as a picture)
                            let typing = false;
                            let listing = false;
                            if typing && !c.under_asked && !listing {
                                c.under_asked = true;
                                c.under_tex = None;
                                v.capture(c.under_shot.clone());
                            } else if !typing && !listing {
                                c.under_asked = false;
                            }
                            if c.under_tex.is_none() {
                                let png = c.under_shot.lock().ok().and_then(|mut g| g.take());
                                if let Some(img) = png.and_then(|p| image::load_from_memory(&p).ok()) {
                                    let img = img.to_rgba8();
                                    let size = [img.width() as usize, img.height() as usize];
                                    c.under_tex = Some(ui.ctx().load_texture(format!("compose-under-{}", c.key), egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::LINEAR));
                                }
                            }
                            if listing && !c.ask_close {
                                match &c.under_tex {
                                    Some(tex) => {
                                        ui.painter().image(tex.id(), rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                                        // a click on the text (its picture, while the list is open): the
                                        // list closes and the text gets the keyboard
                                        let pressed_here = ui.input(|i| i.pointer.any_pressed() && i.pointer.interact_pos().is_some_and(|p| rect.contains(p)));
                                        if pressed_here {
                                            c.focus_editor = true;
                                            ui.ctx().memory_mut(|m| {
                                                if let Some(f) = m.focused() {
                                                    m.surrender_focus(f);
                                                }
                                            });
                                        }
                                    }
                                    None => {
                                        // (the picture is a moment away)
                                        ui.ctx().request_repaint_after(std::time::Duration::from_millis(30));
                                    }
                                }
                            }
                            c.editor_rect = Some(rect);
                            if c.pending.is_none() && listing && !c.ask_close && c.under_tex.is_none() {
                                // no picture (the text was not in yet): the field stays, just below the list
                                let below = [("to", c.key), ("cc", c.key)].into_iter().filter_map(|s| crate::contacts::list_rect(ui.ctx(), s)).map(|r| r.bottom() + 4.0).fold(rect.top(), f32::max);
                                let rest = Rect::from_min_max(Pos2::new(rect.left(), below.min(rect.bottom() - 40.0)), rect.max);
                                v.place(Some(rest));
                            } else {
                                let covered = c.pending.is_some() || c.ask_close || listing || c.snapshot.is_some()
                                    || c.templates.is_some() || c.schedule_input.is_some() || !c.send_warnings.is_empty();
                                v.place(if covered { None } else { Some(rect) });
                                if c.focus_editor && !covered {
                                    c.focus_editor = false;
                                    c.editor_clicked = true;
                                    if !crate::unseen() { v.focus(); } // a test run asks for no focus at all
                                }
                            }
                        }
                    } else {
                        // Editor: takes all the room, or about half when the original is unfolded.
                        let footer = if c.error.is_some() { 24.0 } else { 0.0 };
                        let orig_head = if c.original.is_some() { 30.0 } else { 0.0 };
                        // the signature gets up to half the window (it scrolls if it is taller still)
                        let sig_box = (ui.available_height() * 0.45).clamp(120.0, 340.0);
                        let sig_h = if !has_signature { 0.0 } else if c.signature { 30.0 + sig_box } else { 28.0 };
                        let pics = crate::rich::images(&c.body);
                        let strip_h = if pics.is_empty() { 0.0 } else { 66.0 };
                        let free = (ui.available_height() - footer - orig_head - sig_h - 32.0 - strip_h).max(80.0);
                        let editor_h = if c.original.is_some() && c.show_original { (free * 0.42).max(90.0) } else { free };
                        let hint = if c.original.as_ref().map(|o| !o.forward).unwrap_or(false) { t!("compose.window.hint_reply") } else { t!("compose.window.hint_message") };
                        let edit_id = id(("cedit", c.key));
                        let n_chars = c.body.chars().count();
                        let sel = egui::text_edit::TextEditState::load(ui.ctx(), edit_id)
                            .and_then(|s| s.cursor.char_range())
                            .map(|r| (r.secondary.index.0.min(n_chars), r.primary.index.0.min(n_chars)))
                            .unwrap_or((n_chars, n_chars));
                        let mut new_sel: Option<(usize, usize)> = None;
                        let has_focus = ui.memory(|mem| mem.has_focus(edit_id));
                        // keyboard: Ctrl+B bold, Ctrl+I italics
                        if has_focus {
                            let (b, it) = ui.input_mut(|i| (i.consume_key(egui::Modifiers::COMMAND, egui::Key::B), i.consume_key(egui::Modifiers::COMMAND, egui::Key::I)));
                            if b {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "**", "**"));
                            } else if it {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "*", "*"));
                            }
                        }
                        // pictures pasted (Ctrl+V of a screenshot) or dropped in as files go into the text
                        let (pasted, dropped) = ui.input(|i| {
                            let p: Vec<std::sync::Arc<egui::ColorImage>> = i.events.iter().filter_map(|e| if let egui::Event::PasteImage(img) = e { Some(img.clone()) } else { None }).collect();
                            (p, i.raw.dropped_files.clone())
                        });
                        let mut added: Vec<(String, String, u32)> = Vec::new();
                        for img in &pasted {
                            match crate::rich::store_pasted(img) {
                                Some(picture) => added.push(picture),
                                None => image_read_failed = true,
                            }
                        }
                        for f in &dropped {
                            let path = f.path();
                            if path.as_os_str().is_empty() {
                                continue;
                            }
                            if crate::compose_view::is_picture(&path.to_string_lossy()) {
                                match read_picture(path) {
                                    Some(picture) => added.push(picture),
                                    None => image_read_failed = true,
                                }
                            }
                        }
                        if !added.is_empty() {
                            let at = sel.0.max(sel.1).min(n_chars);
                            let byte = c.body.char_indices().nth(at).map(|(b, _)| b).unwrap_or(c.body.len());
                            let mut ins = String::new();
                            for (cid, file, w) in added {
                                ins.push_str(&format!("\n{}\n", crate::rich::image_tag(&cid, w)));
                                c.images.push((cid, file));
                            }
                            c.body.insert_str(byte, &ins);
                            let end = at + ins.chars().count();
                            new_sel = Some((end, end));
                            c.preview = false;
                        }
                        // formatting: buttons in one line above the text
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 1.0;
                            let tool = |ui: &mut Ui, label: RichText, tip: &str| -> bool {
                                ui.add(egui::Button::new(label).frame(false).min_size(Vec2::new(28.0, 26.0))).on_hover_text(tip).clicked()
                            };
                            if tool(ui, RichText::new("B").font(semibold(15.0)).color(TEXT()), &t!("compose.view.bold")) {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "**", "**"));
                            }
                            if tool(ui, RichText::new("I").italics().size(15.0).color(TEXT()), &t!("compose.view.italic")) {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "*", "*"));
                            }
                            if tool(ui, RichText::new("U").underline().size(15.0).color(TEXT()), &t!("compose.view.underline")) {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "<u>", "</u>"));
                            }
                            if tool(ui, RichText::new("S").strikethrough().size(15.0).color(TEXT()), &t!("compose.view.strike")) {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "~~", "~~"));
                            }
                            ui.add_space(6.0);
                            if tool(ui, RichText::new("A−").size(12.0).color(TEXT()), &t!("compose.view.smaller")) {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "<span style=\"font-size:12px\">", "</span>"));
                            }
                            if tool(ui, RichText::new("A+").size(16.0).color(TEXT()), &t!("compose.view.larger")) {
                                new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, "<span style=\"font-size:18px\">", "</span>"));
                            }
                            ui.menu_button(RichText::new("A").font(semibold(15.0)).color(Color32::from_rgb(0xC6, 0x28, 0x28)), |ui| {
                                for (name, css) in crate::rich::colours() {
                                    let col = u32::from_str_radix(&css[1..], 16).map(|n| Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8)).unwrap_or(TEXT());
                                    if ui.button(RichText::new(format!("■  {name}")).color(col)).clicked() {
                                        new_sel = Some(crate::rich::wrap(&mut c.body, sel.0, sel.1, &format!("<span style=\"color:{css}\">"), "</span>"));
                                        ui.close();
                                    }
                                }
                            })
                            .response
                            .on_hover_text(t!("compose.view.colour"));
                            ui.add_space(6.0);
                            if tool(ui, RichText::new("H").font(semibold(15.0)).color(TEXT()), &t!("compose.view.heading")) {
                                let e = crate::rich::prefix_lines(&mut c.body, sel.0, sel.1, "## ");
                                new_sel = Some((e, e));
                            }
                            if tool(ui, RichText::new("•").size(18.0).color(TEXT()), &t!("compose.view.list")) {
                                let e = crate::rich::prefix_lines(&mut c.body, sel.0, sel.1, "- ");
                                new_sel = Some((e, e));
                            }
                            ui.add_space(8.0);
                            ui.label(RichText::new(t!("compose.view.markdown_hint")).size(11.5).color(MUTED()));
                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                let label = if c.preview { t!("compose.view.edit") } else { t!("compose.view.preview") };
                                if ui.add(egui::Button::new(RichText::new(label).size(12.5)).min_size(Vec2::new(0.0, 24.0))).clicked() {
                                    c.preview = !c.preview;
                                }
                            });
                        });
                        if c.preview {
                            // the message as it will be sent (formatting and pictures)
                            let html = crate::rich::to_html(&c.body);
                            let blocks = html::parse(&format!("<html><body>{html}</body></html>"));
                            let mut fake = Message::blank();
                            fake.inline = c.images.clone();
                            Frame::new().stroke(Stroke::new(1.0, BORDER())).corner_radius(CornerRadius::same(4)).inner_margin(Margin::same(10)).show(ui, |ui| {
                                egui::ScrollArea::vertical().id_salt(("cprev", c.key)).max_height(editor_h - 20.0).min_scrolled_height(editor_h - 20.0).show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    self.render_html(ui, &fake, &blocks);
                                });
                            });
                        } else {
                            let mut layouter = |ui: &Ui, buf: &dyn egui::TextBuffer, wrap: f32| {
                                let job = crate::rich::highlight(buf.as_str(), wrap, TEXT());
                                ui.fonts_mut(|f| f.layout_job(job))
                            };
                            let editor = egui::ScrollArea::vertical()
                                .id_salt(("cbody", c.key))
                                .max_height(editor_h)
                                .min_scrolled_height(editor_h)
                                .show(ui, |ui| {
                                    ui.add_sized(
                                        [ui.available_width(), editor_h],
                                        egui::TextEdit::multiline(&mut c.body).id(edit_id).hint_text(hint).margin(Margin::same(6)).layouter(&mut layouter),
                                    )
                                })
                                .inner;
                            if !c.focused {
                                editor.request_focus();
                                c.focused = true;
                            }
                        }
                        if let Some((a, b)) = new_sel {
                            // back into the text with the same part chosen
                            ui.memory_mut(|mem| mem.request_focus(edit_id));
                            let mut st = egui::text_edit::TextEditState::load(ui.ctx(), edit_id).unwrap_or_default();
                            st.cursor.set_char_range(Some(egui::text_selection::CCursorRange::two(egui::text::CCursor::new(a), egui::text::CCursor::new(b))));
                            st.store(ui.ctx(), edit_id);
                        }
                        // pictures in the text: small previews with size buttons
                        if !pics.is_empty() {
                            let mut change: Option<(std::ops::Range<usize>, Option<u32>)> = None;
                            let mut fake = Message::blank();
                            fake.inline = c.images.clone();
                            egui::ScrollArea::horizontal().id_salt(("cpics", c.key)).max_height(64.0).show(ui, |ui| {
                                ui.with_layout(Layout::left_to_right(Align::Min), |ui| {
                                    for (range, cid, w) in &pics {
                                        Frame::new().stroke(Stroke::new(1.0, BORDER())).corner_radius(CornerRadius::same(4)).inner_margin(Margin::same(4)).show(ui, |ui| {
                                            ui.horizontal(|ui| {
                                                ui.spacing_mut().item_spacing.x = 2.0;
                                                if let (key, ImgState::Ready(bytes)) = self.image_bytes(&fake, &format!("cid:{cid}")) {
                                                    ui.add(egui::Image::from_bytes(format!("bytes://cpic/{key}"), egui::load::Bytes::Shared(bytes)).fit_to_exact_size(Vec2::new(64.0, 44.0)));
                                                }
                                                ui.vertical(|ui| {
                                                    ui.label(RichText::new(format!("{w} px")).size(11.5).color(MUTED()));
                                                    ui.horizontal(|ui| {
                                                        if ui.small_button("−").on_hover_text(t!("compose.view.pic_smaller")).clicked() {
                                                            change = Some((range.clone(), Some(((*w as f32) * 0.8) as u32).map(|x| x.max(60))));
                                                        }
                                                        if ui.small_button("+").on_hover_text(t!("compose.view.pic_larger")).clicked() {
                                                            change = Some((range.clone(), Some((((*w as f32) * 1.25) as u32).min(1400))));
                                                        }
                                                        if ui.small_button("✕").on_hover_text(t!("compose.view.pic_remove")).clicked() {
                                                            change = Some((range.clone(), None));
                                                        }
                                                    });
                                                });
                                            });
                                        });
                                        let _ = cid;
                                    }
                                });
                            });
                            if let Some((range, w)) = change {
                                let tag_cid = pics.iter().find(|p| p.0 == range).map(|p| p.1.clone()).unwrap_or_default();
                                match w {
                                    Some(w) => c.body.replace_range(range, &crate::rich::image_tag(&tag_cid, w)),
                                    None => c.body.replace_range(range, ""),
                                }
                            }
                        }
                        // The selected account’s signature can be left out.
                        if has_signature {
                            ui.add_space(2.0);
                            ui.checkbox(&mut c.signature, RichText::new(t!("compose.view.add_signature")).size(12.5).color(MUTED()));
                            if c.signature {
                                // as it will be sent: with its look and graphics
                                egui::ScrollArea::vertical().id_salt(("csig", c.key)).max_height(sig_box).show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.add_space(24.0);
                                        ui.vertical(|ui| self.signature_preview(ui, c.account));
                                    });
                                });
                            }
                        }

                        // The original message, compact and foldable.
                        if let Some(o) = &c.original {
                            ui.add_space(4.0);
                            let when = format!("{} {}", i18n::short_day_month(o.date.date()), o.date.format("%H:%M"));
                            let head = format!(
                                "{}  {}  ·  {}  ·  {}",
                                if c.show_original { "⌄" } else { "›" },
                                o.title(),
                                o.from_name,
                                when
                            );
                            let (hr, hresp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::click());
                            if hresp.hovered() {
                                ui.painter().rect_filled(hr, CornerRadius::same(3), HOVER());
                            }
                            line(ui.painter(), Pos2::new(hr.left() + 4.0, hr.top() + 3.0), &head, 13.0, MUTED(), hr.width() - 8.0);
                            if hresp.on_hover_text(if c.show_original { t!("compose.view.fold") } else { t!("compose.view.unfold") }).clicked() {
                                c.show_original = !c.show_original;
                            }
                            if c.show_original {
                                let box_h = (ui.available_height() - footer).max(60.0);
                                let fr = Frame::new()
                                    .fill(SURFACE())
                                    .corner_radius(CornerRadius::same(3))
                                    .inner_margin(Margin { left: 14, right: 8, top: 8, bottom: 8 })
                                    .show(ui, |ui| {
                                        ui.set_width(ui.available_width() - 2.0);
                                        egui::ScrollArea::vertical()
                                            .id_salt(("orig", c.key))
                                            .max_height(box_h - 16.0)
                                            .show(ui, |ui| {
                                                ui.spacing_mut().item_spacing.y = 2.0;
                                                let to = if o.to.is_empty() { "—".to_string() } else { o.to.clone() };
                                                ui.label(
                                                    RichText::new(t!("compose.original.from_to_line", name = o.from_name, addr = o.from_addr, to = to))
                                                        .small()
                                                        .color(MUTED()),
                                                );
                                                let mut meta = t!("compose.original.date_subject_line", date = o.stamp(false), subject = o.subject).into_owned();
                                                if !o.attachments.is_empty() {
                                                    meta.push_str(&format!("   📎 {}", o.attachments.join(", ")));
                                                }
                                                ui.label(RichText::new(meta).small().color(MUTED()));
                                                ui.add_space(6.0);
                                                ui.add(egui::Label::new(RichText::new(&o.body).size(13.0).color(ICON())).wrap());
                                            });
                                    });
                                let rr = fr.response.rect;
                                ui.painter().vline(rr.left() + 1.5, rr.y_range(), Stroke::new(3.0, BORDER()));
                            }
                        }
                    }
                    if let Some(e) = &c.error {
                        ui.colored_label(FLAG, e);
                    }
                });
                if c.ask_close {
                    let existing = c.draft_id.is_some();
                    let mut choice: Option<&'static str> = None;
                    let frame = Frame::new()
                        .fill(BG())
                        .stroke(Stroke::new(1.0, BORDER()))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::same(20))
                        .shadow(egui::epaint::Shadow { offset: [0, 8], blur: 28, spread: 0, color: Color32::from_black_alpha(70) });
                    let asked = egui::Modal::new(id(("ask-close", c.key))).frame(frame).show(root.ctx(), |ui| {
                        ui.set_width(400.0);
                        ui.label(RichText::new(if existing { t!("compose.ask.save_changes_q") } else { t!("compose.ask.keep_q") }).font(semibold(17.0)).color(TEXT()));
                        ui.add_space(4.0);
                        ui.label(RichText::new(t!("compose.ask.not_sent")).color(MUTED()));
                        if c.schedule.is_some() {
                            ui.small(t!("compose.schedule.draft_loses_time"));
                        }
                        ui.add_space(14.0);
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing.x = 8.0;
                            if ui.add(egui::Button::new(RichText::new(if existing { t!("compose.ask.save_changes") } else { t!("compose.window.save_draft") }).color(Color32::WHITE)).fill(ACCENT()).min_size(Vec2::new(0.0, 30.0))).clicked() {
                                choice = Some("draft");
                            }
                            if ui.add(egui::Button::new(if existing { t!("compose.ask.discard_changes") } else { t!("compose.window.discard") }).min_size(Vec2::new(0.0, 30.0))).clicked() {
                                choice = Some(if existing { "close" } else { "discard" });
                            }
                            if ui.add(egui::Button::new(t!("compose.ask.back")).min_size(Vec2::new(0.0, 30.0))).clicked() {
                                choice = Some("back");
                            }
                        });
                    });
                    if asked.should_close() && choice.is_none() {
                        choice = Some("back");
                    }
                    match choice {
                        Some("back") => {
                            c.ask_close = false;
                            c.shot_tex = None;
                        }
                        Some(o) => {
                            c.ask_close = false;
                            outcome = Some(o);
                        }
                        None => {}
                    }
                }
                if !c.send_warnings.is_empty() {
                    let mut back = false;
                    let mut accept_warnings = false;
                    let modal = egui::Modal::new(id(("compose-checks", c.key))).show(root.ctx(), |ui| {
                        ui.heading(t!("compose.safety.title"));
                        for warning in &c.send_warnings {
                            ui.label(warning.as_ref());
                        }
                        ui.horizontal(|ui| {
                            back = ui.button(t!("compose.ask.back")).clicked();
                            accept_warnings = ui.button(t!("compose.safety.send_anyway")).clicked();
                        });
                    });
                    if back || modal.should_close() || accept_warnings {
                        c.send_warnings.clear();
                    }
                    if !accept_warnings && c.send_warnings.is_empty() {
                        c.checked_message = None;
                        c.prepared_files = None;
                    }
                    if accept_warnings {
                        outcome = Some("confirm_send");
                    }
                } else if let Some(mut input) = c.schedule_input.take() {
                    let mut done = false;
                    let modal = egui::Modal::new(id(("compose-schedule", c.key))).show(root.ctx(), |ui| {
                        ui.heading(t!("compose.schedule.label"));
                        ui.label(t!("compose.schedule.local"));
                        ui.horizontal_wrapped(|ui| {
                            for (label, monday) in [(t!("compose.schedule.tomorrow"), false), (t!("compose.schedule.monday"), true)] {
                                if ui.button(label).clicked() {
                                    if let Some(when) = features::preset(monday) {
                                        input = when.format("%Y-%m-%d %H:%M").to_string();
                                    }
                                }
                            }
                        });
                        ui.label(t!("compose.schedule.format"));
                        ui.text_edit_singleline(&mut input);
                        let when = chrono::NaiveDateTime::parse_from_str(input.trim(), "%Y-%m-%d %H:%M").ok()
                            .filter(|when| when.and_local_timezone(Local).single().is_some_and(|time| time > Local::now()));
                        ui.horizontal_wrapped(|ui| {
                            if ui.add_enabled(when.is_some(), egui::Button::new(t!("compose.schedule.set"))).clicked() {
                                c.schedule = when;
                                done = true;
                            }
                            if ui.button(t!("compose.schedule.remove")).clicked() {
                                c.schedule = None;
                                done = true;
                            }
                            done |= ui.button(t!("compose.ask.back")).clicked();
                        });
                    });
                    if !done && !modal.should_close() {
                        c.schedule_input = Some(input);
                    }
                } else if let Some(mut form) = c.templates.take() {
                    if self.compose_templates(root.ctx(), c, &from_acc, &mut form) {
                        c.templates = Some(form);
                    }
                }
                if !root.ctx().embed_viewports() {
                    window_edges(root);
                }
                if shoot_here {
                    shoot_step(root.ctx(), &shot_path, shot_frames, &shot_image);
                }
            });
            if c.snapshot.is_some() || c.preparing_html.is_some() {
                continue;
            }
            if image_read_failed {
                c.ask_close |= c.pending.is_some_and(|(o, _)| o == "closing");
                c.pending = None;
                c.clear_send_approval();
                c.error = Some(t!("compose.error.image_read_failed").into_owned());
                outcome = outcome.filter(|o| matches!(*o, "discard" | "close"));
            }
            // closing: first the field's latest content, then: nothing written → gone at once,
            // something written → the question "zachować jako szkic?"
            if std::env::var("POCZTA_CLOSE_TEST").is_ok() && c.start_html.is_some() && self.opened.elapsed().as_secs() > 9 {
                // test: the window closed with its ✕ (once)
                use std::sync::atomic::{AtomicBool, Ordering};
                static CLOSED: AtomicBool = AtomicBool::new(false);
                if !CLOSED.swap(true, Ordering::Relaxed) {
                    open = false;
                }
            }
            if !open && outcome.is_none() && !c.ask_close {
                outcome = Some("closing");
            }
            if c.switching_sender.is_some() {
                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                continue;
            }
            // A new edit or attachment picker invalidates the old send before any snapshot can complete it.
            let editing = c.picking.is_some() || c.templates.is_some() || c.inserting_template || c.schedule_input.is_some();
            if !keep_pending_envelope(envelope, || c.pending_envelope(), editing)
                || (editing && matches!(outcome, Some("send" | "confirm_send"))) {
                c.pending = None;
                c.clear_send_approval();
                c.error = Some(t!("compose.safety.changed").into_owned());
                outcome = outcome.filter(|o| !matches!(*o, "send" | "confirm_send"));
            }
            if c.picking.is_some() {
                if outcome == Some("draft") { outcome = None; }
                if c.pending.is_some_and(|(action, _)| action == "draft") { c.pending = None; }
            }
            // the formatted field: first get what it holds right now, then send / save
            if matches!(outcome, Some("discard" | "close" | "closing")) {
                c.pending = None;
                c.clear_send_approval();
            } else if (ai_was_active || c.ai.is_some()) && matches!(outcome, Some("send" | "confirm_send" | "draft")) {
                c.pending = None;
                c.clear_send_approval();
                c.error = Some(t!("compose.error.wait_ai").into_owned());
                outcome = None;
            }
            if let Some(v) = c.web.as_ref() {
                if let Some(o) = outcome.take() {
                    if matches!(o, "discard" | "close") {
                        outcome = Some(o);
                    } else {
                        // Only the most recent explicit action may use a snapshot.
                        c.pending = Some((o, v.next_question()));
                    }
                }
                if !c.inserting_template {
                    if let Some(action) = completed_action(&mut c.pending, editor_snapshot) {
                        outcome = Some(action);
                    }
                }
                if c.pending.is_some() {
                    ctx.request_repaint();
                }
            }
            if was_pending && c.pending.is_none() {
                if let Some(v) = &c.web { v.resume_editing(); }
            }
            if outcome == Some("closing") {
                let text_same = match (&c.web_html, &c.start_html) {
                    (Some(now), Some(start)) => now == start,
                    (None, _) => c.body == c.start_body,
                    (Some(_), None) => false,
                };
                let untouched = text_same && c.subject == c.start_subject && c.files == c.start_files
                    && c.to == c.start_to && c.cc == c.start_cc && c.account == c.start_account
                    && c.sender_submission == c.start_submission
                    && c.signature == c.start_signature && c.schedule.is_none();
                outcome = if untouched {
                    // an existing draft stays as it was; a new message is simply dropped
                    Some(if c.draft_id.is_some() { "close" } else { "discard" })
                } else {
                    c.ask_close = true;
                    c.shot_tex = None;
                    if let Some(v) = c.web.as_ref() {
                        v.capture(c.shot.clone());
                    }
                    ctx.request_repaint();
                    None
                };
            }
            if let Some(o) = outcome.and_then(|o| self.composer_outcome(c, o)) {
                closed.push((i, o));
            }
        }
        // (windows opened meanwhile, e.g. by an AI draft, come after the ones drawn)
        composers.append(&mut self.composers);
        self.composers = composers;
        for (i, o) in closed.into_iter().rev() {
            self.finish_composer(i, o, None);
        }
    }

    pub(super) fn poll_snapshots(&mut self) {
        if !self.composers.iter().any(|c| c.snapshot.is_some() || c.preparing_html.is_some()) {
            return;
        }
        let mut composers = std::mem::take(&mut self.composers);
        let mut closed = Vec::new();
        for (i, c) in composers.iter_mut().enumerate() {
            if let Some(job) = &c.preparing_html {
                match job.try_recv() {
                    Ok((action, Ok(prepared))) => {
                        c.preparing_html = None;
                        closed.push((i, action, Some(prepared)));
                    }
                    Ok((_, Err(error))) => {
                        c.preparing_html = None;
                        c.prepared_files = None;
                        c.error = Some(t!("core.outbox.error", error = error).into_owned());
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => (),
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        c.preparing_html = None;
                        c.prepared_files = None;
                        c.error = Some(t!("core.outbox.unreadable").into_owned());
                    }
                }
                continue;
            }
            if c.snapshot.is_none() { continue; }
            let mut outcome = None;
            let mut copies = Vec::new();
            super::outbox::snapshot(&mut c.snapshot, &mut copies, &mut outcome, &mut c.error, &self.ctx);
            if let Some(o) = outcome {
                c.prepared_files = Some(CheckedFiles { original: c.files.clone(), copies, for_send: o == "send" });
                if let Some(o) = self.composer_outcome(c, o) {
                    closed.push((i, o, None));
                }
            }
        }
        self.composers = composers;
        for (i, o, prepared) in closed.into_iter().rev() {
            self.finish_composer(i, o, prepared);
        }
    }

    fn composer_save_error(&self, c: &Compose, action: &str) -> Option<std::borrow::Cow<'static, str>> {
        let sending = matches!(action, "send" | "confirm_send");
        let touches_draft = action == "discard" && c.draft_id.is_some();
        if sending || action == "draft" || touches_draft {
            if self.db.is_none() || self.loading.is_some() || self.read_only || self.queue_save_error || self.shot.is_some() {
                return Some(t!("core.outbox.no_save"));
            }
            if c.draft_id.is_some_and(|id| {
                self.store.deliveries.contains_key(&id) || !self.msg(id).is_some_and(|m| {
                    m.folder == Folder::Drafts && Some(m.date) == c.draft_version
                })
            }) {
                return Some(t!("compose.error.draft_changed"));
            }
        }
        if (sending || action == "draft") && c.page.is_some() && !c.web_failed
            && !self.ctx.embed_viewports() && c.web_html.is_none()
        {
            return Some(t!("compose.error.editor_unavailable"));
        }
        if sending {
            return if c.ai.is_some() {
                Some(t!("compose.error.wait_ai"))
            } else if !c.sender_email.eq_ignore_ascii_case(&self.account_ref(c.account).email)
                || c.sender_submission != crate::net::submission_id(self.account_ref(c.account))
            {
                Some(t!("ui.settings.account.signature_changed_sender"))
            } else if let Some(error) = recipient_error(&c.to, &c.cc) {
                Some(error)
            } else if c.schedule.is_some_and(|at| at.and_local_timezone(Local).single().is_none_or(|dt| dt <= Local::now())) {
                Some(t!("compose.schedule.expired"))
            } else {
                None
            };
        }
        None
    }

    fn composer_outcome(&self, c: &mut Compose, action: &'static str) -> Option<&'static str> {
        if let Some(error) = self.composer_save_error(c, action) {
            c.error = Some(error.into_owned());
            c.prepared_files = None;
            c.checked_message = None;
            return None;
        }
        let sending = matches!(action, "send" | "confirm_send");
        let action_normalized = if sending { "send" } else { action };
        if action == "confirm_send" {
            let current = c.checked_message(self.account_ref(c.account), &self.store.compose_domains);
            if !approval_matches(c.checked_message.take().as_ref(), &current) {
                c.prepared_files = None;
                c.error = Some(t!("compose.safety.changed").into_owned());
                return None;
            }
        }
        if matches!(action_normalized, "send" | "draft") && !c.files.is_empty() && c.prepared_files.as_ref().is_none_or(|f| f.original != c.files || (sending && !f.for_send)) {
            c.checked_message = None;
            let mut outcome = Some(action_normalized);
            super::outbox::snapshot(&mut c.snapshot, &mut c.files, &mut outcome, &mut c.error, &self.ctx);
            if c.snapshot.is_some() {
                self.ctx.request_repaint();
                return None;
            }
        }
        if c.files.is_empty() {
            c.prepared_files = None;
        }
        if sending && action != "confirm_send" {
            c.send_warnings = c.check_send(&self.store.compose_domains);
            if !c.send_warnings.is_empty() {
                c.checked_message = Some(c.checked_message(self.account_ref(c.account), &self.store.compose_domains));
                self.ctx.request_repaint();
                return None;
            }
        }
        if matches!(action_normalized, "send" | "draft") {
            let (tx, rx) = std::sync::mpsc::channel();
            let ctx = self.ctx.clone();
            let body = c.body.clone();
            let web = c.web_html.clone();
            let images = c.images.clone();
            let original = c.original.clone();
            let sender = (c.signature && sending).then(|| self.account_for(c.account));
            std::thread::spawn(move || {
                let result = prepare_html(body, web, images, original, sender, sending);
                let _ = tx.send((action_normalized, result));
                ctx.request_repaint();
            });
            c.preparing_html = Some(rx);
            self.ctx.request_repaint();
            return None;
        }
        Some(action_normalized)
    }

    fn finish_composer(&mut self, i: usize, o: &'static str, prepared: Option<PreparedHtml>) {
        if let Some(error) = self.composer_save_error(&self.composers[i], o) {
            self.composers[i].error = Some(error.into_owned());
            self.composers[i].prepared_files = None;
            return;
        }
        if matches!(o, "send" | "draft") && prepared.is_none() { return; }
        let mut c = self.composers.remove(i);
        self.touched = true;
        crate::diag::log(format!("message window closed: {o}"));
        if o == "close" {
            return;
        }
        if o == "discard" {
            if let Some(id) = c.draft_id.filter(|&id| self.msg(id).is_some_and(|m| m.folder == Folder::Drafts)) {
                self.store.messages.retain(|m| m.id != id);
                self.store.reply_headers.remove(&id);
                self.store.native_sources.remove(&id);
                self.invalidate_draft(id);
                self.track_save(id);
            }
            return;
        }
        if let Some(prepared) = c.prepared_files.take() {
            c.files = prepared.copies;
        }
        let Some(PreparedHtml { body, inline, path, native_source }) = prepared else { return };
        let folder = if o == "send" { Folder::Outbox } else { Folder::Drafts };
        let id = match c.draft_id.filter(|&id| self.msg(id).is_some_and(|m| m.folder == Folder::Drafts)) {
            Some(id) => id,
            None => {
                let id = self.store.new_id();
                self.store.messages.push(Message {
                    id,
                    folder,
                    account: 0,
                    from_name: String::new(),
                    from_addr: String::new(),
                    to: String::new(),
                    cc: String::new(),
                    subject: String::new(),
                    body: String::new(),
                    date: Local::now().naive_local(),
                    read: true,
                    flagged: false,
                    attachments: vec![],
                    sample: false,
                    html_path: String::new(),
                    inline: vec![],
                    attachment_files: vec![],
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
                });
                id
            }
        };
        let acc = self.account_for(c.account);
        if let Some(m) = self.msg_mut(id) {
            m.account = c.account;
            m.uid = None;
            m.wire_id = None;
            m.mail_id = None;
            m.folder = folder;
            m.from_name = acc.display_name.clone();
            m.from_addr = c.sender_email.clone();
            m.to = c.to.clone();
            m.cc = c.cc.clone();
            m.subject = c.subject.clone();
            m.body = body;
            // (the text in memory is the one to save, also when the old one was never read)
            m.on_disk = false;
            m.body_path.clear();
            m.date = Local::now().naive_local();
            m.sample = false;
            // drafts keep their pictures; sent mail shows as sent (formatted)
            m.inline = inline;
            m.html_path = path;
            m.attachments = c.files.iter().map(|f| std::path::Path::new(f).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()).collect();
            m.attachment_files = c.files.clone();
            // changed by the person (an untouched window closes without saving): AI agents may
            // no longer rewrite it
            m.ai_editable = false;
        }
        if let Some(mut source) = native_source {
            source.signature = c.signature;
            self.store.native_sources.insert(id, source);
        } else {
            self.store.native_sources.remove(&id);
        }
        if let Some(headers) = c.reply_headers.take() {
            self.store.reply_headers.insert(id, headers);
        } else {
            self.store.reply_headers.remove(&id);
        }
        self.invalidate_draft(id);
        if o == "send" {
            self.enqueue_mail(id, c.schedule);
        } else {
            self.track_save(id);
        }
    }
}

/// A MIME image may also have been listed as a removable attachment.
/// Only an actual image source in the rendered message can keep it inline.
fn referenced_images(html: &str, mut images: Vec<(String, String)>) -> Vec<(String, String)> {
    if images.is_empty() { return images; }
    let doc = scraper::Html::parse_fragment(html);
    let mut ids: std::collections::HashSet<_> = doc.tree.values().filter_map(|node| {
        let el = node.as_element()?;
        if el.name() != "img" { return None; }
        let src = el.attr("src")?.trim();
        src.get(..4)?.eq_ignore_ascii_case("cid:").then(|| src[4..].to_ascii_lowercase())
    }).collect();
    ids.retain(|cid| !cid.is_empty() && crate::compose_view::inline_file(&images, cid).is_some());
    images.retain(|(cid, _)| ids.remove(&cid.to_ascii_lowercase()));
    images
}

fn prepare_html(
    mut body: String, web: Option<String>, images: Vec<(String, String)>,
    original: Option<Original>, sender: Option<Account>, sending: bool,
) -> std::io::Result<PreparedHtml> {
    let mut native_source = None;
    let (html, inline) = if let Some(web) = web {
        if sending { crate::compose_view::convert_email(&web, true)? } else { (web, vec![]) }
    } else {
        let boundary = body.len();
        let quoted = original.as_ref().map(Original::as_text).unwrap_or_default();
        let mut inline = if images.is_empty() { images } else { referenced_images(&crate::rich::to_html(&body), images) };
        let quote = original.as_ref().and_then(Original::as_html);
        let saved = match (&original, &quote) {
            (Some(o), Some(html)) => Some(crate::model::SavedQuote {
                path: crate::model::cache_put_checked(html.as_bytes(), "html")?,
                inline: referenced_images(html, o.inline.clone()),
            }),
            (Some(o), None) if !o.html_path.is_empty() && sending => return Err(std::io::Error::other("Missing quoted HTML")),
            (Some(o), None) if !o.html_path.is_empty() => Some(crate::model::SavedQuote {
                path: o.html_path.clone(), inline: o.inline.clone(),
            }),
            _ => None,
        };
        let mut source = crate::model::NativeDraft { markup: None, signature: false, boundary, quote: saved };
        if !sending {
            body.push_str(&quoted);
            return Ok(PreparedHtml { body, inline, path: String::new(), native_source: Some(source) });
        }
        let sender = sender.as_ref().filter(|a| crate::signature::usable(a));
        let (plain, html) = build_bodies(&body, &quoted, sender, quote.as_deref());
        body.push_str(&quoted);
        source.markup = Some(body);
        native_source = Some(source);
        body = plain;
        if let Some(sender) = sender { inline.extend(sender.signature_images.iter().cloned()); }
        if let Some(saved) = native_source.as_ref().and_then(|s| s.quote.as_ref()) {
            inline.extend(saved.inline.iter().cloned());
        }
        let mut seen = std::collections::HashSet::new();
        inline.retain(|pair| seen.insert(pair.clone()));
        (html, inline)
    };
    let path = crate::model::cache_put_checked(html.as_bytes(), "html")?;
    Ok(PreparedHtml { body, inline, path, native_source })
}

fn saved_editor_html(draft: Option<&Message>) -> std::io::Result<Option<String>> {
    let Some(m) = draft.filter(|m| !m.html_path.is_empty()) else { return Ok(None) };
    let html = std::fs::read_to_string(&m.html_path)?;
    Ok(Some(crate::compose_view::show_cids(&html, &m.inline)))
}

fn restore_quote(body: &mut String, source: &crate::model::NativeDraft, draft: &Message) -> Option<Original> {
    let boundary = source.boundary;
    if boundary >= body.len() || !body.is_char_boundary(boundary) { return None; }
    let mut quote = Original::from(&Message::blank(), false);
    quote.date = draft.date;
    quote.saved_quote = true;
    if let Some(saved) = &source.quote {
        quote.html_path.clone_from(&saved.path);
        quote.inline.clone_from(&saved.inline);
    }
    quote.body = body.split_off(boundary);
    Some(quote)
}

fn split_native_quote(body: &str) -> (&str, &str) {
    body.split_at(body.find("\n\n------ ").unwrap_or(body.len()))
}

fn recipient_error(to: &str, cc: &str) -> Option<std::borrow::Cow<'static, str>> {
    match (crate::net::recipient_mailboxes(to), crate::net::recipient_mailboxes(cc)) {
        (Ok(to), Ok(_)) if to.is_empty() => Some(t!("compose.error.no_recipient")),
        (Ok(_), Ok(_)) => None,
        _ => Some(t!("compose.error.invalid_recipient")),
    }
}

fn read_picture(path: &std::path::Path) -> Option<(String, String, u32)> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    crate::rich::store_picture(&std::fs::read(path).ok()?, &ext)
}

fn plain_quote_content(quote: &str) -> String {
    if quote.is_empty() {
        return String::new();
    }
    format!("<div class=\"pz-quote\">{}</div>", crate::signature::text_to_html(quote.trim_start()))
}

pub(super) fn unverified_html(html: &str) -> String {
    format!("<div class=\"pz-unverified\">{html}</div>")
}

pub(super) fn plain_editor_content(body: &str) -> String {
    let (own, quote) = split_native_quote(body);
    unverified_html(&crate::signature::text_to_html(own)) + &plain_quote_content(quote)
}

/// The message as it is sent: plain text, and formatted (the Markdown written turned into HTML),
/// with the signature (if any) put in above the quoted earlier message.
fn build_bodies(mine: &str, quoted: &str, sig: Option<&crate::model::Account>, quote_html: Option<&str>) -> (String, String) {
    let mut plain = crate::rich::plain(mine.trim_end());
    let mut html = format!("<div class=\"pz-message\" style=\"font-family:Arial,sans-serif;font-size:14px\">{}", crate::rich::to_html(mine.trim_end()));
    if let Some(acc) = sig {
        if !acc.signature_text.trim().is_empty() {
            plain.push_str(&format!("\n\n-- \n{}", acc.signature_text.trim()));
        }
        let sig_html = if acc.signature_html.trim().is_empty() { crate::signature::text_to_html(&acc.signature_text) } else { acc.signature_html.clone() };
        html.push_str(&format!("<br><div class=\"pz-sig\">{sig_html}</div>"));
    }
    plain.push_str(quoted);
    if let Some(q) = quote_html {
        // the message answered or forwarded, as it looked
        html += &format!("<div class=\"pz-quote\" style=\"margin-top:14px\">{q}</div>");
    } else if !quoted.trim().is_empty() {
        html += &format!(
            "<div class=\"pz-quote\" style=\"margin-top:14px;padding-left:10px;border-left:2px solid #ccc;color:#555\">{}</div>",
            crate::signature::text_to_html(quoted.trim())
        );
    }
    html += "</div>";
    (plain, html)
}

/// Adds files to the attachments of a message (each once).
pub(super) fn add_files(list: &mut Vec<String>, new: Vec<String>) {
    for f in new {
        if !list.iter().any(|x| x.eq_ignore_ascii_case(&f)) {
            list.push(f);
        }
    }
}

/// „Dodaj do DW” on a mailto: link in the text: its addresses (separated by , or ;, taken from a
/// mail, so only ones the sending side reads back unchanged) go to `cc`, with the name from the
/// contacts, each once in `to` and `cc` (a person picked after „@” goes to "Do": the two swapped).
fn add_cc(to: &str, cc: &mut String, addrs: &str, contacts: &[crate::contacts::Contact]) {
    // a quoted address could hide a separator, and splitting it would make another one
    if addrs.contains('"') {
        return;
    }
    for a in addrs.split([',', ';']).map(str::trim) {
        if a.parse::<lettre::message::Mailbox>().map(|m| m.email.to_string()).as_deref() != Ok(a) {
            continue;
        }
        let has = |list: &str| crate::model::people_in(list).into_iter().any(|(_, addr)| addr.eq_ignore_ascii_case(a));
        if has(to) || has(cc) {
            continue;
        }
        // (the name from the contacts, the address exactly as given)
        let who = contacts.iter().find(|k| k.addr.eq_ignore_ascii_case(a)).map(|k| crate::contacts::Contact::person(&k.name, a).text()).unwrap_or_else(|| a.to_string());
        let kept = cc.trim_end().trim_end_matches([',', ';']).trim_end().len();
        cc.truncate(kept);
        if !cc.is_empty() {
            cc.push_str(", ");
        }
        cc.push_str(&who);
    }
}

#[cfg(test)]
mod tests {
    use super::{approval_matches, CheckedMessage};

    #[test]
    fn old_send_snapshot_cannot_complete_a_new_draft_request() {
        let mut pending = Some(("send", 42));
        assert_eq!(super::completed_action(&mut pending, None), None);
        pending = Some(("draft", 43));
        assert_eq!(super::completed_action(&mut pending, Some(42)), None);
        assert_eq!(super::completed_action(&mut pending, Some(43)), Some("draft"));
        assert_eq!(pending, None);
    }

    #[test]
    fn edited_envelope_or_open_picker_invalidates_pending_send() {
        let envelope = |to: &str| super::PendingEnvelope {
            to: to.into(),
            cc: String::new(),
            subject: "Subject".into(),
            attachments: vec!["file.pdf".into()],
        };
        let approved = || Some(envelope("alice@example.test"));
        assert!(super::keep_pending_envelope(approved(), || envelope("alice@example.test"), false));
        assert!(!super::keep_pending_envelope(approved(), || envelope("bob@example.test"), false));
        assert!(!super::keep_pending_envelope(approved(), || envelope("alice@example.test"), true));
    }

    #[test]
    fn native_forward_reopens_with_its_quoted_image_and_one_signature() {
        let sender = crate::model::Account { signature_text: "Sender".into(), signature_auto: false, ..Default::default() };
        let (_, html) = super::build_bodies("Note", "Chart below", Some(&sender),
            Some(r#"<p>Chart below</p><img src="cid:chart">"#));
        let mut draft = crate::model::Message::blank();
        draft.html_path = crate::model::cache_put_checked(html.as_bytes(), "html").unwrap();
        draft.inline.push(("chart".into(), crate::model::cache_put_checked(b"chart-image", "png").unwrap()));
        let opened = super::saved_editor_html(Some(&draft)).unwrap().unwrap();
        let (sent, inline) = crate::compose_view::convert_email(&crate::compose_view::body_of(&opened), true).unwrap();
        assert_eq!(sent.matches("pz-sig").count(), 1);
        assert!(sent.contains("Chart below") && sent.contains("pz-quote"));
        assert_eq!(inline.len(), 1);
        assert_eq!(std::fs::read(&inline[0].1).unwrap(), b"chart-image");
        assert!(sent.contains(&format!("cid:{}", inline[0].0)));
        let mut original = super::Original::from(&draft, true);
        draft.attachments.push("private.EML".into());
        assert!(super::Original::from(&draft, true).inline.is_empty());
        assert!(super::Original::from(&draft, false).inline.is_empty());
        draft.attachments.clear();
        original.html_path = crate::model::cache_put_checked(br#"<p>Chart below</p><img src="cid:CHART">"#, "html").unwrap();
        original.body = "Chart below".into();
        original.inline.push(("removed".into(), "removed.png".into()));
        let queued = super::prepare_html("See chart below".into(), None, vec![], Some(original), Some(sender.clone()), true).unwrap();
        assert_eq!(queued.inline, draft.inline);
        assert_eq!(queued.native_source.as_ref().unwrap().quote.as_ref().unwrap().inline, draft.inline);
        let source: crate::model::NativeDraft = serde_json::from_slice(&serde_json::to_vec(&queued.native_source.unwrap()).unwrap()).unwrap();
        let mut body = source.markup.clone().unwrap();
        let restored = super::restore_quote(&mut body, &source, &draft).unwrap();
        let saved = super::prepare_html(body, None, queued.inline, Some(restored), None, false).unwrap();
        let mut body = saved.body;
        let restored = super::restore_quote(&mut body, &saved.native_source.unwrap(), &draft).unwrap();
        let again = super::prepare_html(body, None, saved.inline, Some(restored), Some(sender), true).unwrap();
        let html = std::fs::read_to_string(again.path).unwrap();
        assert_eq!(html.matches("pz-sig").count(), 1);
        assert_eq!(std::fs::read_to_string(queued.path).unwrap(), html);
        assert_eq!(again.inline, draft.inline);
        draft.html_path = "missing-draft-file.html".into();
        assert!(super::saved_editor_html(Some(&draft)).is_err());
        let mut missing = super::Original::from(&draft, true);
        missing.body = "Quoted text".into();
        let saved = super::prepare_html("Note".into(), None, vec![], Some(missing), None, false).unwrap();
        let mut body = saved.body;
        assert!(body.contains("Quoted text"));
        let original = super::restore_quote(&mut body, &saved.native_source.unwrap(), &draft);
        assert!(super::prepare_html(body, None, vec![], original, None, true).is_err());
    }

    #[test]
    fn native_only_embeds_images_referenced_by_rendered_markup() {
        let ambiguous = vec![("chart".into(), "visible.png".into()), ("CHART".into(), "private.png".into())];
        let tag = r#"<img src="cid:chart">"#;
        assert_eq!(crate::compose_view::show_cids(tag, &ambiguous), tag);
        assert!(super::referenced_images(tag, ambiguous).is_empty());
        let images = vec![("chart".to_string(), "chart.png".to_string())];
        for markup in ["<img src='cid:chart'>", "![chart](cid:chart)"] {
            let saved = super::prepare_html(markup.into(), None, images.clone(), None, None, false).unwrap();
            assert_eq!(saved.inline, images);
            let sent = super::prepare_html(saved.body, None, saved.inline, None, None, true).unwrap();
            assert_eq!(sent.inline, images);
        }
        assert!(super::referenced_images("chart <a href='cid:chart'>link</a><!-- <img src='cid:chart'> -->", images).is_empty());
    }

    #[test]
    fn native_draft_keeps_inline_markup_and_protects_the_quote_on_reopen() {
        let cid = "test-image@poczta";
        let source = format!("**Own message**\n{}\n\n------ Quoted ------\nPrivate quoted text", crate::rich::image_tag(cid, 100));
        let inline = vec![(cid.into(), "picture.png".into())];
        let prepared = super::prepare_html(source.clone(), None, inline.clone(), None, None, false).unwrap();
        assert_eq!(prepared.native_source.as_ref().unwrap().boundary, source.len());
        assert!(prepared.native_source.unwrap().markup.is_none());
        assert_eq!(prepared.body, source);
        assert_eq!(prepared.inline, inline);
        let mine = "**Own message**\n\n------ Warunki ------\nTerms";
        let quoted = "\n\n------ Quoted ------\nPrivate quoted text";
        let mut reopened = format!("{mine}{quoted}");
        let draft = crate::model::Message::blank();
        let source_info = crate::model::NativeDraft { markup: None, signature: false, boundary: mine.len(), quote: None };
        let original = super::restore_quote(&mut reopened, &source_info, &draft).unwrap();
        let saved = super::prepare_html(reopened, None, vec![], Some(original), None, false).unwrap();
        let mut reopened = saved.body;
        let quote = super::restore_quote(&mut reopened, &saved.native_source.unwrap(), &draft).unwrap();
        assert_eq!(reopened, mine);
        assert_eq!(quote.as_text(), quoted);
        let (mine, quoted) = super::split_native_quote(&source);
        let (plain, html) = super::build_bodies(mine, quoted, None, None);
        assert!(!plain.contains(cid));
        assert!(html.contains(&format!("cid:{cid}")));
        assert!(html.contains("<strong>Own message</strong>"));
        let html = super::plain_editor_content(&plain);
        assert!(!super::features::own_text("", Some(&html)).contains("Private quoted text"));
        assert!(html.contains("Private quoted text"));
    }

    #[test]
    fn template_heading_does_not_replace_written_text_with_the_quote() {
        let own = "Oferta\n\n------ Warunki ------\nTermin płatności 7 dni";
        let quote = "\n\n------ Oryginał ------\nPytanie";
        let (plain, html) = super::build_bodies(own, quote, None, Some("<p>Pytanie</p>"));
        assert!(plain.contains("Termin płatności 7 dni"));
        assert!(html.contains("Termin płatności 7 dni"));
        assert!(html.contains("<p>Pytanie</p>"));
        assert!(super::features::unresolved(&super::features::own_text(
            "Oferta\n\n------ Warunki ------\n{first_name}", None,
        )));
        assert!(super::plain_editor_content("Odpowiedź\n\n-- \nPodpis\n\n------ Oryginał ------\nPytanie")
            .contains("<div class=\"pz-unverified\">"));
    }

    #[test]
    fn warning_confirmation_requires_the_same_message() {
        let approved = CheckedMessage {
            to: "alice@example.test".into(),
            body: "przesyłam załącznik".into(),
            html: Some("<p>przesyłam załącznik</p>".into()),
            files: vec!["copy/original.pdf".into()],
            ..Default::default()
        };
        assert!(approval_matches(Some(&approved), &approved));
        let updated_html = CheckedMessage { html: Some("<p>updated by AI</p>".into()), ..approved.clone() };
        assert!(!approval_matches(Some(&approved), &updated_html));
        assert!(!approval_matches(None, &updated_html));
        let changed_attachment = CheckedMessage { files: vec!["copy/replacement.pdf".into()], ..Default::default() };
        let original_attachment = CheckedMessage { files: vec!["copy/original.pdf".into()], ..Default::default() };
        assert!(!approval_matches(Some(&original_attachment), &changed_attachment));
    }

    #[test]
    fn formatted_fallback_marks_quote_for_reopened_composer() {
        let (body, html) = super::build_bodies("Moja odpowiedź", "\n\n------ Poprzednia wiadomość", None, None);
        assert!(body.contains("Poprzednia wiadomość"));
        assert!(html.contains("<div class=\"pz-quote\""));
        let (_, html) = super::build_bodies("Moja odpowiedź", "", None, Some("<p>Quote</p>"));
        assert!(html.contains("<div class=\"pz-quote\" style=\"margin-top:14px\"><p>Quote</p></div>"));
    }

    #[test]
    fn add_cc_once_with_name() {
        let contacts = [crate::contacts::Contact::person("Laura K", "laura@x.pl")];
        let mut cc = "Ola <ola@x.pl>, ".to_string();
        super::add_cc("ewa@x.pl", &mut cc, "LAURA@x.pl,ewa@x.pl,ola@x.pl,a b@x.pl,anna@;new@x.pl", &contacts);
        // (the name from the contacts, the address as the link gave it)
        assert_eq!(cc, "Ola <ola@x.pl>, Laura K <LAURA@x.pl>, new@x.pl");
        let mut named = String::new();
        super::add_cc("", &mut named, "jan@x.pl", &[crate::contacts::Contact::person("Kowalski, Jan", "jan@x.pl")]);
        assert_eq!(crate::model::people_in(&named), [("Kowalski, Jan".into(), "jan@x.pl".into())]);
        let mut quoted = String::new();
        super::add_cc("", &mut quoted, "\"a,b@x.pl,c\"@x.pl", &[]);
        assert_eq!(quoted, "");
        let mut empty = String::new();
        super::add_cc("", &mut empty, "z@x.pl", &[]);
        assert_eq!(empty, "z@x.pl");
    }

    #[test]
    fn group_addresses_for_at() {
        // the addresses as saved in the book: good ones, a quoted one, a broken one and lines
        // carrying a second address after a „<”
        let emails = ["ala@x.pl", " bob@x.pl ", "\"a b\"@x.pl", "zle@", "anna@x.pl> <obcy@x.pl", "błędny <obcy@x.pl"];
        let g = crate::contacts::Contact::group("G", vec!["Ala <3 <ala@x.pl>".into()], emails.iter().map(|e| e.to_string()).collect());
        assert_eq!(g.addrs(), "ala@x.pl,bob@x.pl");
        assert_eq!(crate::contacts::Contact::person("Ewa", "ewa@x.pl").addrs(), "ewa@x.pl");
    }
}
