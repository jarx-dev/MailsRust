use super::*;

/// Seconds between automatic full checks while every account's waiting (IDLE) connection works.
const SYNC_BACKUP: f64 = 600.0;

impl MailApp {
    /// A newer build is swapped in when nothing would be lost or disturbed: nothing being written
    /// or sent, and the window minimized, behind other windows for 2 minutes or untouched for 10
    /// minutes. The app then closes as usual (saving everything) and the new build starts in its place.
    pub(super) fn install_update(&mut self, ctx: &egui::Context) {
        if ctx.input(|i| !i.events.is_empty() || i.pointer.is_moving()) {
            self.last_input = self.clock();
        }
        if let Some(p) = self.update_rx.as_ref().and_then(|rx| rx.try_recv().ok()) {
            self.update_staged = Some(p);
        }
        let Some(staged) = self.update_staged.clone() else { return };
        let (minimized, focused) = ctx.input(|i| (i.viewport().minimized.unwrap_or(false), i.viewport().focused.unwrap_or(true)));
        // behind other windows (or the desktop, Win+D: not minimized for Windows) for 2 minutes
        // with no pointer over it either: the new build starts minimized
        let behind = !focused && !self.hidden && self.clock() - self.last_input > 120.0;
        let quiet = self.hidden || minimized || behind || self.clock() - self.last_input > 600.0;
        let working = !self.awaiting_commit.is_empty() || !self.sending.is_empty() || !self.pending_saves.is_empty()
            || !self.pending_cancellations.is_empty() || self.queue_save_error || !self.composers.is_empty()
            || self.busy > 0 || self.ops_running || self.receiving || !self.pending_ops.is_empty() || self.quitting
            || self.signing_in || self.book_rx.is_some() || self.chat_holds_text() || self.rules_busy || self.files_pending > 0;
        // forms hold their text only in memory; reading windows get input the main window doesn't see
        let open = self.editor.is_some() || self.sig_edit.is_some() || self.book_edit.is_some() || self.extra_edit.is_some() || self.rule_edit.is_some() || !self.readers.is_empty() || !self.previews.is_empty();
        if !quiet || working || open || self.account_open || self.account_edit.is_some()
            || !self.undo_deadlines.is_empty()
            || super::outbox::delivery_imminent(&self.store.deliveries, chrono::Utc::now().timestamp_millis()) {
            ctx.request_repaint_after(std::time::Duration::from_secs(30));
            return;
        }
        self.update_staged = None;
        // the new build starts as this one is: in the tray, minimized, or shown
        let start = if self.hidden { Some("--tray") } else if minimized || behind { Some("--minimized") } else { None };
        match crate::update::apply(&staged, start) {
            Ok(()) => {
                crate::diag::log("update: new build in place, closing for the restart");
                self.quit();
            }
            Err(e) => {
                crate::diag::log(format!("update: not installed: {e}"));
                // looked for again (the staged file is reused), e.g. after a passing file lock
                self.update_rx = crate::update::start();
            }
        }
    }

    /// Takes over the mailbox once it has been read from disk (see `new`).
    pub(super) fn poll_loading(&mut self, frame: &eframe::Frame) {
        let Some(rx) = &self.loading else { return };
        let (db, from_db, entries, mut incomplete) = match rx.try_recv() {
            Ok(Loaded::All(db, from_db, entries, incomplete)) => (db, from_db, entries, incomplete),
            Ok(Loaded::Newest(store, reader)) => {
                // the newest messages to look at while the rest is read (nothing is saved, sent
                // or done with them: the window is just to look at, see `ui`)
                self.store = store;
                self.preview = Some(reader);
                self.touched = true;
                self.refresh_caches();
                if self.selected.is_none() {
                    self.selected = self.visible_ids().first().copied();
                }
                crate::diag::log(format!("startup: newest messages shown {} ms after opening", self.opened.elapsed().as_millis()));
                self.ctx.request_repaint();
                return;
            }
            Err(_) => {
                // meanwhile, get the browser view for formatted mail ready (it takes a moment to
                // start), from the second frame on so the window itself shows first
                // (only for the browser view kept as a fallback: emails are drawn by the app)
                if self.drawn >= 2 && self.shot.is_none() && std::env::var("POCZTA_BLITZ").is_err() {
                    self.mail_view.prepare(frame);
                }
                self.ctx.request_repaint_after(std::time::Duration::from_millis(30));
                return;
            }
        };
        self.loading = None;
        // the message picked among the newest ones only: the real newest is chosen below (older
        // mail fetched later has higher numbers, so the preview may not have it)
        if self.preview.take().is_some() {
            self.selected = None;
        }
        // (a build that can't read the mailbox it finds is not confirmed to its update guard)
        let loaded = from_db.is_some();
        // nothing in the database yet: the older single-file storage, moved over once
        let old = if from_db.is_none() { frame.storage().and_then(|s| eframe::get_value::<Store>(s, "store")) } else { None };
        let mut migrating = old.is_some() && db.is_some() && !incomplete;
        self.read_only |= incomplete;
        let mut store = match (from_db, old) {
            (Some(s), _) => s,
            (None, Some(mut s)) => {
                incomplete |= !prepare_store(&mut s);
                if incomplete {
                    self.read_only = true;
                    migrating = false;
                }
                s
            }
            (None, None) => Store::sample(),
        };
        if store.account.oauth_client_id.trim().is_empty() {
            if let Some((id, secret)) = crate::oauth::builtin_client() {
                store.account.oauth_client_id = id;
                store.account.oauth_client_secret = secret;
            }
        }
        if db.is_none() && crate::db::path().exists() {
            // the mailbox is open in another window of the app (or can't be opened): never
            // save anything from here, it would overwrite the real mailbox
            self.read_only = true;
            crate::diag::log("startup: the mailbox is in use by another window; this one won't save");
        }
        // the saved encrypted password belongs to the password just read from it
        self.protected_pw = Some(store.account.password.clone());
        self.store = store;
        self.queue_save_error = db.as_ref().is_some_and(|db| db.session_failed);
        self.db = db;
        self.touched = true;
        if self.shot.is_none() && (!self.read_only || incomplete) {
            // Fail the update before the user can edit in a session the guard would terminate.
            crate::update::startup_complete(loaded && !incomplete);
        }
        if !self.read_only && self.shot.is_none() {
            self.update_rx = crate::update::start();
        }
        if incomplete {
            self.set_status(t!("core.sync.incomplete"));
        } else if self.read_only {
            self.set_status(t!("core.sync.already_open"));
        }
        if migrating {
            if let Some(d) = self.db.as_ref() {
                d.forget_pictures_mark();
            }
            self.save_now = true;
        }
        self.refresh_caches();
        if let Some(d) = self.db.as_ref() {
            self.finder.set_reader(d.reader());
        }
        if let Some(e) = entries {
            self.finder.prebuild(e, self.struct_sig, &self.ctx);
        }
        if self.selected.is_none() {
            self.selected = self.visible_ids().first().copied();
            if let Some(id) = self.selected {
                self.actions.push(Action::Show(id));
            }
        }
        crate::diag::log(format!("startup: mailbox shown {} ms after opening", self.opened.elapsed().as_millis()));
        crate::diag::give_back_memory();
        if std::env::var("POCZTA_START").as_deref() == Ok("openwindow") {
            // test: the formatted newsletter opened in a window of its own, as after a double click
            if let Some(id) = self.store.messages.iter().find(|m| !m.html_path.is_empty()).map(|m| m.id) {
                self.actions.push(Action::OpenWindow(id));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("closetest") {
            // test: the window's close button pressed (it should only minimize)
            self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("emptyreply") {
            // test: a reply opened and closed without writing anything
            if let Some(id) = self.selected {
                self.actions.push(Action::Reply(id, false));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("webreply") {
            // test: a reply in the formatted writing field, with a signature that has a photo
            let photo = crate::model::cache_put(&std::fs::read("assets/poczta.png").unwrap_or_default(), "png");
            let a = &mut self.store.account;
            a.signature_on = true;
            a.signature_text = "Aleks Nowicki
specjalista ds. Informatyki".into();
            a.signature_html = "<table style=\"font-family:Arial,sans-serif;font-size:14px\"><tr><td style=\"width:90px;vertical-align:top\"><img src=\"cid:photo\" width=\"72\" style=\"border-radius:50%\"></td><td style=\"vertical-align:top\"><strong style=\"font-size:16px;color:rgb(0,91,170)\">Aleks <span style=\"color:rgb(198,40,40)\">Nowicki</span></strong><br>specjalista ds. Informatyki<br><span style=\"color:#777\">tel. 600-100-200</span></td></tr></table>".into();
            a.signature_images = vec![("photo".into(), photo)];
            a.signature_auto = false;
            if let Some(id) = self.selected {
                self.actions.push(Action::Reply(id, false));
            }
        }
        self.restore_ai_shares();
        if std::env::var("POCZTA_START").as_deref() == Ok("aidraft") && std::env::var_os("POCZTA_DATA_DIR").is_some() {
            // test: an AI agent's reply draft keeps the quoted message formatted, with its pictures
            // (a message with pictures of its own, when the mailbox has one)
            let with_pictures = self.store.messages.iter().rev().find(|m| m.folder == Folder::Inbox && !m.inline.is_empty() && !m.html_path.is_empty()).map(|m| m.id);
            if let Some(id) = with_pictures.or(self.selected) {
                let pictures = self.msg(id).map(|m| (m.html_path.is_empty(), m.inline.len()));
                // Markdown the agent writes, and a picture / raw HTML that must stay text
                let md = "**Bold** text\n\n## Heading\n\n- one\n- two\n\n| A | B |\n|---|--:|\n| x | 1 |\n\n![p](file:///C:/Windows/win.ini) <img src=\"file:///C:/Windows/win.ini\"> [bad](javascript:alert(1)) [ok](https://example.com)";
                let said = self.save_ai_draft(&crate::share::Draft::reply(id, md.into()));
                let html = said.as_ref().ok().and(self.store.messages.last()).map(|m| std::fs::read_to_string(&m.html_path).unwrap_or_default()).unwrap_or_default();
                // what sending it would put inside the email (the quote's pictures only)
                let sent = crate::compose_view::to_email(&crate::compose_view::body_of(&html)).1;
                crate::diag::log(format!(
                    "aidraft: original (no html, pictures) {pictures:?}; saved {}, html {} bytes, quote {}, signature {}, img {}, bold {}, heading {}, list {}, table {}, agent html as text {}, bad link dropped {}, good link {}, pictures sent {}, agent file sent {}",
                    said.is_ok(),
                    html.len(),
                    html.contains("pz-quote-head"),
                    html.contains("pz-sig"),
                    html.matches("<img").count(),
                    html.contains("<strong>Bold</strong>"),
                    html.contains("<h2>Heading</h2>"),
                    html.contains("<li>two</li>"),
                    html.contains("<table class=\"md\""),
                    html.contains("&lt;img src="),
                    !html.contains("javascript:"),
                    html.contains("<a href=\"https://example.com\">ok</a>"),
                    sent.len(),
                    sent.iter().any(|(_, f)| f.to_ascii_lowercase().ends_with("win.ini"))
                ));
                // the agent rewrites its draft: same number, no second draft, the new text shown;
                // a message that is not an AI draft is refused
                if let Some(did) = said.as_ref().ok().and(self.store.messages.last()).map(|m| m.id) {
                    let count = self.store.messages.len();
                    let again = self.save_ai_draft(&crate::share::Draft { replace: Some(did), ..crate::share::Draft::reply(id, "**Rewritten** text".into()) });
                    let m = self.msg(did);
                    let html = m.map(|m| std::fs::read_to_string(&m.html_path).unwrap_or_default()).unwrap_or_default();
                    let new_text = html.contains("<strong>Rewritten</strong>") && m.is_some_and(|m| m.body.starts_with("**Rewritten** text"));
                    let refused = self.save_ai_draft(&crate::share::Draft { replace: Some(id), ..crate::share::Draft::reply(id, "x".into()) }).is_err();
                    // (the writing window is only listed, never drawn: it is taken away at once)
                    self.open_composer(String::new(), String::new(), String::new(), String::new(), Some(did), None);
                    let open_refused = self.save_ai_draft(&crate::share::Draft { replace: Some(did), ..crate::share::Draft::reply(id, "x".into()) }).is_err();
                    self.composers.pop();
                    if let Some(m) = self.msg_mut(did) {
                        m.ai_editable = false;
                    }
                    let changed_refused = self.save_ai_draft(&crate::share::Draft { replace: Some(did), ..crate::share::Draft::reply(id, "x".into()) }).is_err();
                    crate::diag::log(format!(
                        "aidraft replace: ok {}, same count {}, new text {new_text}, old text gone {}, quote {}, non-draft refused {refused}, open refused {open_refused}, changed by person refused {changed_refused}",
                        again.is_ok(),
                        self.store.messages.len() == count,
                        !html.contains("<h2>Heading</h2>"),
                        html.contains("pz-quote-head"),
                    ));
                }
            }
        }
        self.start_agents();
    }

    /// Drafts written by an AI agent: they go to Drafts, ready to check and send.
    pub(super) fn poll_ai_drafts(&mut self) {
        while let Ok(d) = self.hub.drafts.try_recv() {
            if d.replace.is_some_and(|id| self.pending_saves.contains(&id)) {
                if let Some(tx) = d.done {
                    let _ = tx.send(Err("A change to this draft is still being saved. Check Drafts before retrying.".into()));
                }
                continue;
            }
            let said = self.save_ai_draft(&d);
            if let Err(e) = &said {
                crate::diag::log(format!("agents: draft not saved: {e}"));
            }
            if let Some(tx) = d.done {
                match said {
                    Ok(message) => self.draft_receipts.push((tx, message)),
                    Err(error) => { let _ = tx.send(Err(error)); }
                }
            }
        }
    }

    fn save_ai_draft(&mut self, d: &crate::share::Draft) -> Result<String, String> {
        // (this window only reads the mailbox another window has open: a draft would be lost)
        if self.read_only || self.queue_save_error || self.db.is_none() || self.loading.is_some() || self.shot.is_some() {
            return Err("The mailbox is unavailable for saving drafts.".into());
        }
        // a draft rewritten in place: only one an agent wrote and the person has not changed, still
        // a draft, not being sent or edited (the writing window would save its own copy over it)
        if let Some(rid) = d.replace {
            match self.msg(rid).filter(|m| m.id < reading::FILE_IDS) {
                None => return Err(format!("There is no draft {rid}.")),
                Some(m) if m.folder != Folder::Drafts || !m.ai_editable || self.sending.contains(&rid) => {
                    return Err(format!("Message {rid} is not a draft written by AI and left unchanged by the person; only those can be replaced. Create a new draft instead."))
                }
                Some(_) if self.composers.iter().any(|c| c.draft_id == Some(rid)) => {
                    return Err(format!("Draft {rid} is open in Poczta's writing window; ask the person to close it first."))
                }
                Some(_) => {}
            }
        }
        let (account, to, cc, subject, body, orig) = match d.reply_to {
            Some(oid) => {
                if !self.compose_body_ready(oid) { return Err("The original message is unavailable.".into()); }
                let orig = self.msg(oid).filter(|m| m.id < reading::FILE_IDS).cloned().ok_or_else(|| format!("There is no message {oid}."))?;
                // the reply goes from the account the message came to, to the people Poczta picks
                let (to, cc, subject) = self.reply_heads(&orig, d.reply_all);
                let quoted = Original::from(&orig, false);
                let mut body = d.body.clone();
                body.push_str(&quoted.as_text());
                (orig.account, to, cc, subject, body, Some(quoted))
            }
            None => {
                let from = d.from.trim().to_lowercase();
                let account = match from.as_str() {
                    "" => 0,
                    _ => (0..=self.store.extra.len() as u32)
                        .find(|a| self.account_ref(*a).email.to_lowercase() == from)
                        .ok_or_else(|| format!("No account has the address {}.", d.from.trim()))?,
                };
                (account, d.to.clone(), d.cc.clone(), d.subject.clone(), d.body.clone(), None)
            }
        };
        // formatted like a draft left in the writing field: the agent's Markdown as HTML, the
        // signature and the quoted message as it looked, with its pictures
        let text = crate::rich::agent_to_html(&d.body);
        let html_path = crate::model::cache_put_checked(self.start_content(account, &text, orig.as_ref()).as_bytes(), "html")
            .map_err(|e| format!("Could not store formatted draft: {e}"))?;
        let acc = self.account_for(account);
        let id = d.replace.unwrap_or_else(|| self.store.new_id());
        self.store.native_sources.remove(&id);
        let headers = orig.as_ref().and_then(|o| self.store.reply_headers.get(&o.id).cloned()
            .or_else(|| (!o.from_addr.eq_ignore_ascii_case(&acc.email)).then(|| (o.to.clone(), o.cc.clone()))));
        if let Some(headers) = headers {
            self.store.reply_headers.insert(id, headers);
        } else {
            self.store.reply_headers.remove(&id);
        }
        let said = format!(
            "Draft {id} {} in Drafts ({}): to {to}{}, subject \"{subject}\". Nothing was sent; the person checks and sends it in Poczta (show_in_poczta opens it).",
            if d.replace.is_some() { "rewritten" } else { "saved" },
            acc.email,
            if cc.is_empty() { String::new() } else { format!(", cc {cc}") }
        );
        if d.replace.is_some() {
            let from_name = acc.display_name.clone();
            let from_addr = acc.email.clone();
            if let Some(m) = self.msg_mut(id) {
                m.account = account;
                m.uid = None;
                m.wire_id = None;
                m.mail_id = None;
                m.from_name = from_name;
                m.from_addr = from_addr;
                m.to = to;
                m.cc = cc;
                m.subject = subject;
                m.body = body;
                m.body_path.clear();
                m.on_disk = false;
                m.html_path = html_path;
                m.date = Local::now().naive_local();
            }
            // (the reading pane keeps a shown message by its number, also while hidden: the new
            // text is loaded again; a translation of the old one is dropped, also one on its way)
            self.invalidate_draft(id);
            self.track_save(id);
            self.touched = true;
            return Ok(said);
        }
        self.store.messages.push(Message {
            id,
            folder: Folder::Drafts,
            account,
            from_name: acc.display_name.clone(),
            from_addr: acc.email.clone(),
            to,
            cc,
            subject,
            body,
            date: Local::now().naive_local(),
            read: true,
            flagged: false,
            attachments: vec![],
            sample: false,
            html_path,
            inline: vec![],
            attachment_files: vec![],
            labels: vec![],
            uid: None,
            body_path: String::new(),
            partial: false,
            snippet: String::new(),
            on_disk: false,
            ai: true,
            ai_editable: true,
            auth: String::new(),
            wire_id: None,
            mail_id: None,
        });
        self.track_save(id);
        self.touched = true;
        Ok(said)
    }

    pub(super) fn invalidate_draft(&mut self, id: u64) {
        self.prefs.ai_shares.retain(|share| share.1 != id);
        self.hub.revoke_message(id);
        self.mail_view.forget(id);
        // A pending capture still owns the old slot and cannot repopulate the new one.
        self.mail_view.shot = Default::default();
        if self.mail_shot.as_ref().is_some_and(|(sid, _)| *sid == id) { self.mail_shot = None; }
        if self.email_asked.1 == id { self.email_asked = (0, 0); }
        self.unreadable_bodies.remove(&id);
        self.previews.retain(|p| p.msg != id);
        if self.html_cache.as_ref().map(|c| c.0) == Some(id) { self.html_cache = None; }
        if self.email_pic.as_ref().is_some_and(|p| p.id == id) { self.email_pic = None; }
        self.translations.remove(&id);
        self.show_translated.remove(&id);
        self.translating.remove(&id);
        if self.readers.iter().any(|r| r.msg.id == id) {
            if let Some(m) = self.msg(id).cloned() {
                for r in self.readers.iter_mut().filter(|r| r.msg.id == id) {
                    r.msg = m.clone();
                    r.web = None;
                    r.last = None;
                    r.tries = 0;
                }
            } else {
                self.readers.retain(|r| r.msg.id != id);
            }
        }
    }

    /// What AI agents ask for (MCP), answered between frames from what the app holds; the
    /// searching and reading itself happens on the server's threads.
    pub(super) fn poll_agent_asks(&mut self) {
        use crate::mcp::{Ask, Full, Head};
        while let Ok(ask) = self.hub.asks.try_recv() {
            match ask {
                Ask::Search(tx) => {
                    let _ = tx.send(self.finder.snapshot());
                }
                Ask::Heads(ids, filter, tx) => {
                    // (messages changed this frame: the positions are made again first)
                    if self.touched {
                        self.refresh_caches();
                    }
                    // (by the index only: an id gone from the mailbox is skipped, not looked for)
                    let heads = ids
                        .iter()
                        .filter_map(|id| self.index.get(id).and_then(|&i| self.store.messages.get(i)).filter(|m| m.id == *id))
                        .filter(|m| m.id < reading::FILE_IDS)
                        .filter(|m| filter.keeps(m, &self.account_ref(m.account).email))
                        .take(filter.limit)
                        .map(|m| Head::of(m, &self.account_ref(m.account).email))
                        .collect();
                    let _ = tx.send(heads);
                }
                Ask::Message(id, tx) => {
                    let full = self.msg(id).filter(|m| m.id < reading::FILE_IDS).cloned().map(|msg| Full {
                        account: self.account_ref(msg.account).email.clone(),
                        reader: self.db.as_ref().map(|d| d.reader()).or_else(|| self.preview.clone()),
                        msg,
                    });
                    if full.as_ref().is_some_and(|f| f.msg.partial) {
                        // (asked for by an agent, as if the person opened it: tried again after a failure)
                        self.fetch_full_if_partial(id, true);
                    }
                    let _ = tx.send(full);
                }
                Ask::Show(id, tx) => {
                    let Some(m) = self.msg(id).filter(|m| m.id < reading::FILE_IDS) else {
                        let _ = tx.send(Err(format!("There is no message {id}.")));
                        continue;
                    };
                    let draft = m.folder == Folder::Drafts;
                    let ctx = self.ctx.clone();
                    self.show_window(&ctx);
                    if !draft {
                        self.actions.push(Action::OpenWindow(id));
                    } else if !self.edit_draft(id) {
                        let _ = tx.send(Err(format!("Could not open draft {id} in Poczta.")));
                        continue;
                    }
                    crate::diag::log(format!("agents: message {id} shown"));
                    let _ = tx.send(Ok(if draft { "The draft is open in Poczta's writing window." } else { "The message is open in a window of its own in Poczta." }.to_string()));
                }
            }
        }
    }

    /// New unread mail came: a sound, the taskbar button blinks, and (when the window is not in
    /// front) a note in the corner of the screen. In the tray, the window comes back onto the
    /// taskbar minimized (without taking the keyboard), so the new mail shows there.
    pub(super) fn new_mail(&mut self, ids: Vec<u64>) {
        crate::diag::log(format!("new mail: {} unread", ids.len()));
        if !self.prefs.notify || ids.is_empty() || crate::unseen() {
            return;
        }
        crate::notify::sound();
        let (focused, minimized) = self.ctx.input(|i| (i.viewport().focused.unwrap_or(false), i.viewport().minimized.unwrap_or(false)));
        if focused && !minimized && !self.hidden && std::env::var("POCZTA_NOTIFY_TEST").is_err() {
            return;
        }
        if self.hidden {
            if let Some(h) = self.main_hwnd {
                self.hidden = false;
                self.start_hidden = false;
                self.shown_by_mail = true;
                show_minimized(h);
            }
        }
        self.ctx.send_viewport_cmd(egui::ViewportCommand::RequestUserAttention(egui::UserAttentionType::Informational));
        let newest = ids.iter().filter_map(|id| self.msg(*id)).max_by_key(|m| m.date);
        let (from, subject, from_addr) = newest
            .map(|m| (if m.from_name.trim().is_empty() { m.from_addr.clone() } else { m.from_name.clone() }, m.subject.clone(), m.from_addr.clone()))
            .unwrap_or_default();
        // the sender's picture as in the list: the company logo (when known), or coloured initials
        let logo = self.logo_for(&from_addr).and_then(|(_, b)| image::load_from_memory(&b).ok()).map(|i| i.to_rgba8());
        let [r, g, b, _] = crate::theme::avatar_color(&from).to_array();
        let n = ids.len();
        let head = crate::i18n::plural("core.sync.toast_head", n);
        let subject_shown = if subject.trim().is_empty() { t!("core.sync.no_subject").into_owned() } else { subject.clone() };
        crate::popup::show(
            crate::popup::Note {
                head,
                from: from.clone(),
                subject: subject_shown,
                dark: self.prefs.dark,
                logo,
                initials: crate::model::initials(&from),
                color: (r as u32) << 16 | (g as u32) << 8 | b as u32,
            },
            8,
            self.popup_click.0.clone(),
            self.ctx.clone(),
        );
        self.popup = Some(NewMail { ids, chat: None, day: None });
        self.ctx.request_repaint();
    }

    /// The other messages of the same conversation (received and sent), oldest first: same
    /// subject without "Re:", "Fwd:" and the like, and at least one person in common.
    /// Groups all messages by conversation subject, on another thread (it takes a moment with
    /// tens of thousands of messages); opening a message then finds its conversation at once.
    pub(super) fn start_topics(&mut self) {
        struct TopicInput {
            id: u64,
            subject: String,
            sent: bool,
            date: NaiveDateTime,
            from: String,
            to: String,
            cc: String,
            auto: bool,
        }
        // Lowercasing and joining recipients happen on the background thread, off the UI thread.
        let subjects: Vec<TopicInput> = self
            .store
            .messages
            .iter()
            .filter(|x| !matches!(x.folder, Folder::Trash | Folder::Junk | Folder::Drafts | Folder::Outbox))
            .map(|x| {
                let sent = x.folder == Folder::Sent;
                let auto = !sent && x.labels.iter().any(|l| l.eq_ignore_ascii_case(crate::autoresponder::LABEL));
                TopicInput {
                    id: x.id,
                    subject: x.subject.clone(),
                    sent,
                    date: x.date,
                    from: if sent { String::new() } else { x.from_addr.clone() },
                    to: if sent { x.to.clone() } else { String::new() },
                    cc: if sent { x.cc.clone() } else { String::new() },
                    auto,
                }
            })
            .collect();
        let sig = self.struct_sig;
        let (tx, rx) = channel();
        self.topics_rx = Some(rx);
        let ctx = self.ctx.clone();
        std::thread::spawn(move || {
            crate::diag::background_thread();
            let t = std::time::Instant::now();
            let mut map: HashMap<String, Vec<u64>> = HashMap::new();
            let mut info: TopicInfo = HashMap::new();
            let mut fwd: std::collections::HashSet<u64> = std::collections::HashSet::new();
            let mut auto_answered: std::collections::HashSet<u64> = std::collections::HashSet::new();
            for TopicInput { id, subject: subj, sent, date, from, to, cc, auto } in subjects {
                if sent && is_forward_subject(&subj) {
                    fwd.insert(id);
                }
                let topic = thread_subject(&subj);
                if topic.len() >= 3 {
                    let from = if sent { String::new() } else { from.to_lowercase() };
                    let rcpt = if !sent {
                        String::new()
                    } else if cc.is_empty() {
                        to.to_lowercase()
                    } else {
                        format!("{to},{cc}").to_lowercase()
                    };
                    map.entry(topic).or_default().push(id);
                    info.insert(id, (sent, date, from, rcpt));
                    if auto {
                        auto_answered.insert(id);
                    }
                }
            }
            map.retain(|_, v| v.len() > 1);
            // a message you forwarded: your "Fwd:" sent after it in the same conversation (the
            // latest message before the forward is the one that went on)
            let mut forwarded: HashMap<u64, u64> = HashMap::new();
            for ids in map.values() {
                for f in ids {
                    let Some((true, fdate, _, _)) = info.get(f) else { continue };
                    if !fwd.contains(f) {
                        continue;
                    }
                    let original = ids
                        .iter()
                        .filter(|i| *i != f && !fwd.contains(*i))
                        .filter_map(|i| info.get(i).map(|x| (*i, x.1)))
                        .filter(|(_, d)| d <= fdate)
                        .max_by_key(|(_, d)| *d)
                        .map(|(i, _)| i);
                    if let Some(o) = original {
                        forwarded.entry(o).or_insert(*f);
                    }
                }
            }
            let automatic = autoresponder_replies(&map, &info, &auto_answered);
            // a received message is answered when you wrote to its sender later in the same conversation
            let mut answered: HashMap<u64, NaiveDateTime> = HashMap::new();
            for ids in map.values() {
                let replies: Vec<(&NaiveDateTime, &String)> =
                    ids.iter().filter(|i| !automatic.contains(i)).filter_map(|i| info.get(i)).filter(|x| x.0).map(|x| (&x.1, &x.3)).collect();
                if replies.is_empty() {
                    continue;
                }
                for i in ids {
                    let Some((false, date, from, _)) = info.get(i) else { continue };
                    if from.is_empty() {
                        continue;
                    }
                    if let Some(when) = replies.iter().filter(|(d, to)| *d > date && crate::phish::addressed_to(to, from)).map(|(d, _)| **d).min() {
                        answered.insert(*i, when);
                    }
                }
            }
            crate::diag::took("conversations grouped", t, format!("{} conversations, {} answered messages", map.len(), answered.len()));
            drop(info);
            drop(fwd);
            drop(auto_answered);
            drop(automatic);
            crate::diag::give_back_memory();
            let _ = tx.send((sig, map, answered, forwarded));
            ctx.request_repaint();
        });
    }

    /// The settings of an account (0: the main one).
    pub(super) fn account_ref(&self, a: u32) -> &crate::model::Account {
        if a == 0 {
            &self.store.account
        } else {
            self.store.extra.get(a as usize - 1).map(|x| &x.account).unwrap_or(&self.store.account)
        }
    }

    pub(super) fn account_for(&self, a: u32) -> crate::model::Account {
        self.account_ref(a).clone()
    }

    /// Whether the account in place `a` is still the one a background job was started for
    /// (`id`: its `net::account_id` then). False once it was removed or its server changed.
    pub(super) fn same_account(&self, a: u32, id: &str) -> bool {
        a as usize <= self.store.extra.len() && net::account_id(self.account_ref(a)) == id
    }

    pub(super) fn detach_changed_mailbox(&mut self, acct: u32, previous: &str) {
        if self.same_account(acct, previous) { return; }
        self.invites.clear();
        self.pending_ops.retain(|(a, _)| *a != acct);
        for folder in [Folder::Inbox, Folder::Sent, Folder::Trash, Folder::Junk] {
            *self.sync_slot(acct, folder) = None;
        }
        for m in self.store.messages.iter_mut().filter(|m| m.account == acct) {
            m.uid = None;
        }
        self.db_dirty = true;
        self.save_now = true;
    }

    /// How far a folder of an account is synced.
    pub(super) fn sync_slot(&mut self, a: u32, f: Folder) -> &mut Option<net::SyncState> {
        if a == 0 {
            return match f {
                Folder::Sent => &mut self.store.sent_sync,
                Folder::Trash => &mut self.store.trash_sync,
                Folder::Junk => &mut self.store.junk_sync,
                _ => &mut self.store.sync,
            };
        }
        let x = &mut self.store.extra[a as usize - 1];
        match f {
            Folder::Sent => &mut x.sent_sync,
            Folder::Trash => &mut x.trash_sync,
            Folder::Junk => &mut x.junk_sync,
            _ => &mut x.sync,
        }
    }

    /// Starts receiving the mail of one account (inbox, then sent mail, the bin and spam).
    pub(super) fn start_receive(&mut self, a: u32) {
        let mut known_inbox: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut known_sent: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut known_trash: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut known_junk: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for m in &self.store.messages {
            if m.account != a {
                continue;
            }
            let Some(u) = m.uid else { continue };
            match m.folder {
                Folder::Inbox => {
                    known_inbox.insert(u);
                }
                Folder::Sent => {
                    known_sent.insert(u);
                }
                Folder::Trash => {
                    known_trash.insert(u);
                }
                Folder::Junk => {
                    known_junk.insert(u);
                }
                _ => {}
            }
        }
        let mut state = *self.sync_slot(a, Folder::Inbox);
        if let Some(s) = state.as_mut() {
            if s.oldest_uid == 0 {
                s.oldest_uid = known_inbox.iter().copied().min().unwrap_or(0);
            }
        }
        let others: Vec<(Folder, Option<net::SyncState>, std::collections::HashSet<u32>)> = [
            (Folder::Sent, known_sent),
            (Folder::Trash, known_trash),
            (Folder::Junk, known_junk),
        ]
        .into_iter()
        .map(|(f, known)| {
            let mut st = *self.sync_slot(a, f);
            if let Some(s) = st.as_mut() {
                if s.oldest_uid == 0 {
                    s.oldest_uid = known.iter().copied().min().unwrap_or(0);
                }
            }
            (f, st, known)
        })
        .collect();
        net::receive(self.account_for(a), a, state, known_inbox, others, self.tx.clone(), self.ctx.clone());
    }

    /// Remembers a change to make on the server too, for messages that came from the server's inbox.
    pub(super) fn queue_op(&mut self, id: u64, make: impl FnOnce(u32) -> net::Op) {
        if self.read_only { return; }
        let Some(m) = self.msg(id) else { return };
        let a = m.account;
        if !matches!(m.folder, Folder::Inbox | Folder::Sent | Folder::Trash | Folder::Junk) || !self.account_ref(a).can_connect() {
            return;
        }
        let folder = m.folder;
        if let Some(uid) = m.uid {
            let op = make(uid);
            // the change is made in the folder the message is in on the server
            let validity = self.sync_slot(a, folder).map_or(0, |s| s.uidvalidity);
            self.pending_ops.push((a, (folder, validity, op)));
        }
    }

    /// Sends queued changes to the server, one batch at a time.
    pub(super) fn flush_ops(&mut self) {
        if self.ops_running || self.pending_ops.is_empty() || std::env::var("POCZTA_OFFLINE").is_ok() {
            return;
        }
        // one account at a time (its own server and sign-in); the others go next
        let a = self.pending_ops[0].0;
        let (mine, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending_ops).into_iter().partition(|(x, _)| *x == a);
        self.pending_ops = rest;
        self.ops_running = true;
        self.busy += 1;
        net::run_ops(self.account_for(a), mine.into_iter().map(|(_, o)| o).collect(), self.tx.clone(), self.ctx.clone());
    }

    pub(super) fn can_connect(&self) -> bool {
        self.store.account.can_connect()
    }

    pub(super) fn send_receive(&mut self) {
        if std::env::var_os("POCZTA_OFFLINE").is_some() { return; }
        if crate::google::ready(&self.store.account) && (!self.quiet_sync || self.clock() - self.sig_google_at >= 600.0) {
            self.sig_seen = None;
        }
        if !self.quiet_sync {
            self.gcal_last = -1e9;
        }
        if !self.store.account.is_configured() {
            self.account_open = true;
            self.set_status(t!("core.sync.configure_first"));
            return;
        }
        if !self.store.account.can_connect() {
            self.account_open = true;
            self.set_status(if self.store.account.use_oauth {
                t!("core.sync.sign_in_google_to_connect")
            } else {
                t!("core.sync.enter_password_to_connect")
            });
            return;
        }
        let now = self.clock();
        if self.receiving {
            if now - self.last_sync < 180.0 {
                // A check is already running (perhaps the automatic one): from now on show it,
                // so clicking Odśwież always gives feedback.
                self.quiet_sync = false;
                return;
            }
            // No answer for 3 minutes: treat it as lost and start again.
        }
        self.receiving = true;
        self.last_sync = now;
        self.busy += 1;
        // the main account, then every further one that can sign in
        self.receiving_left = 0;
        for acct in 0..=self.store.extra.len() as u32 {
            if self.account_ref(acct).can_connect() {
                self.start_receive(acct);
                self.receiving_left += 1;
            }
        }
        // (each account answers on its own; the counter of what is running counts them)
        self.busy += self.receiving_left.saturating_sub(1);
    }

    /// Seconds between the automatic full checks. Each signs in anew, so with every account's
    /// waiting connection in place (it tells of new mail and changes at once) and nothing left
    /// to download it is only a backup: every 10 minutes instead of 2, five times fewer sign-ins.
    fn sync_every(&self) -> f64 {
        use std::sync::atomic::Ordering;
        let accounts = (0..=self.store.extra.len() as u32).filter(|&a| self.account_ref(a).can_connect()).count();
        let watching = self.watch.len() == accounts && self.watch.iter().all(|(_, _, live, _)| live.load(Ordering::Relaxed));
        if watching && !self.sync_unfinished() { SYNC_BACKUP } else { 120.0 }
    }

    /// A folder's sync stopped after its time limit, with more to download.
    fn sync_unfinished(&self) -> bool {
        let mut slots = vec![self.store.sync, self.store.sent_sync, self.store.trash_sync, self.store.junk_sync];
        for x in &self.store.extra {
            slots.extend([x.sync, x.sent_sync, x.trash_sync, x.junk_sync]);
        }
        slots.iter().any(|s| s.is_some_and(|s| !s.complete))
    }

    /// Checks for new mail on its own (every `sync_every` seconds), without the "syncing" bubble.
    pub(super) fn auto_sync(&mut self) {
        if self.loading.is_some() || self.read_only || std::env::var("POCZTA_OFFLINE").is_ok() {
            return;
        }
        if self.shot.is_some() || !self.store.account.can_connect() {
            return;
        }
        let now = self.clock();
        let due = self.last_sync < 0.0 || now - self.last_sync >= self.sync_every();
        if due && !self.receiving && !self.ops_running && self.pending_ops.is_empty() {
            self.quiet_sync = true;
            self.send_receive();
        }
        // once, after the first sync: the copied people (DW) of mail stored before they were kept
        if !self.copies_asked && self.last_sync >= 0.0 && !self.receiving && self.store.has_real_mail {
            self.copies_asked = true;
            for a in 0..=self.store.extra.len() as u32 {
                let acc = self.account_for(a);
                if acc.can_connect() && !self.store.copies_read.contains(&acc.email) {
                    self.busy += 1;
                    net::fill_copies(acc, a, self.tx.clone(), self.ctx.clone());
                }
            }
        }
        self.ctx.request_repaint_after(std::time::Duration::from_secs(15));
    }

    /// New mail at once: a connection waits on the server (IMAP IDLE) and the inbox is fetched
    /// as soon as the server reports a change (the regular check stays as a backup: every 10 minutes while it waits, see `sync_every`).
    pub(super) fn watch_inbox(&mut self) {
        use std::sync::atomic::Ordering;
        // the account window edits the sign-in as it is typed: the waiting connections are
        // started again once, after it closes (not on every letter of a password)
        if self.account_open {
            return;
        }
        let usable = self.loading.is_none()
            && !self.read_only
            && self.shot.is_none()
            && std::env::var("POCZTA_OFFLINE").is_err()
            && self.store.account.can_connect()
            && self.store.has_real_mail
            && !self.quitting;
        // one waiting connection for every account that can sign in (each tells of its own inbox;
        // started again when its sign-in changes: new password or Google sign-in)
        let wanted: Vec<(u32, String)> = if usable {
            (0..=self.store.extra.len() as u32).map(|i| (i, self.account_ref(i))).filter(|(_, a)| a.can_connect()).map(|(i, a)| (i, watch_key(a))).collect()
        } else {
            Vec::new()
        };
        self.watch.retain(|(w, stop, ..)| {
            let keep = wanted.iter().any(|(_, x)| x == w);
            if !keep {
                stop.store(true, Ordering::Relaxed);
            }
            keep
        });
        if !usable {
            return;
        }
        for (i, w) in wanted {
            if !self.watch.iter().any(|(x, ..)| *x == w) {
                let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let live = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let (tx, rx) = channel();
                net::watch_inbox(self.account_for(i), stop.clone(), live.clone(), tx, self.ctx.clone());
                self.watch.push((w, stop, live, rx));
            }
        }
        // (what the waiting connections said was taken in by `watched`, earlier in this frame)
        if self.watch_due && !self.receiving && !self.ops_running && self.pending_ops.is_empty() {
            self.watch_due = false;
            crate::diag::log("the server changed (new mail, or a move made here): fetching");
            self.quiet_sync = true;
            self.send_receive();
        } else if self.watch_due {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    /// What the waiting connections said: the inbox changed, so a full check is due; and the new
    /// mail they have read already, taken in as a sync step that only adds messages (nothing is
    /// compared with the server: the window starts past every number, and the sync position
    /// stays as it is), so the new-mail note doesn't wait for the full check. That mail is left
    /// to the full check while a sync is running (its picture of the server may be older than
    /// the mail and would take it for deleted), and when the inbox was never synced or the
    /// server renumbered it.
    fn watched(&mut self) -> Option<NetResult> {
        loop {
            let (key, w) = self.watch.iter().find_map(|(key, _, _, rx)| rx.try_recv().ok().map(|w| (key.clone(), w)))?;
            self.watch_due = true;
            // shortcut: only as good as the app's count of running syncs. After a sync that failed
            // for one account the count stays above zero until the next round, and rounds that
            // overlap after such a failure can still let an older picture through (the message
            // then goes and comes back with the next check). Upgrade: let the sync itself name
            // what is gone, from the numbers it knew when it started.
            if w.new.is_empty() || self.receiving || self.receiving_left > 0 {
                continue;
            }
            let Some(acct) = (0..=self.store.extra.len() as u32).find(|a| watch_key(self.account_ref(*a)) == key) else { continue };
            let Some(state) = (*self.sync_slot(acct, Folder::Inbox)).filter(|s| s.uidvalidity == w.uidvalidity) else { continue };
            // counted as running, like every result `poll_net` takes
            self.busy += 1;
            return Some(NetResult::Received {
                account: net::account_id(self.account_ref(acct)),
                sync: net::InboxSync {
                    acct,
                    folder: Folder::Inbox,
                    new: w.new,
                    flags: Default::default(),
                    labels: Default::default(),
                    window_from: Some(u32::MAX),
                    state,
                    full: false,
                    last: false,
                },
            });
        }
    }

    pub(super) fn poll_topics(&mut self) {
        let Some(rx) = &self.topics_rx else { return };
        if let Ok((sig, map, answered, forwarded)) = rx.try_recv() {
            self.topics_rx = None;
            self.forwarded = Arc::new(forwarded);
            // replies found are kept even if the mailbox changed meanwhile (only better next time)
            self.answered = (self.answered.0.wrapping_add(1), Arc::new(answered));
            self.touched = true;
            if sig == self.struct_sig {
                self.topics = Some((sig, Arc::new(map)));
                *self.thread.borrow_mut() = None;
            } else {
                // the mailbox changed meanwhile: group again
                self.start_topics();
            }
        }
    }

    pub(super) fn poll_net(&mut self) {
        while let Ok((url, bytes)) = self.img_rx.try_recv() {
            if let Some(rest) = url.strip_prefix(LOGO_URL) {
                // A company logo: keep it only if it is a real picture of a useful size, and
                // remember the answer on disk (an empty file means "no logo").
                let domain = rest.split('&').next().unwrap_or("").to_string();
                let good = bytes.filter(|b| {
                    image::load_from_memory(b).map(|img| img.width() >= 32 && img.height() >= 32).unwrap_or(false)
                });
                let file = crate::model::cache_dir().join(format!("logo-{domain}.img"));
                let _ = std::fs::write(&file, good.as_deref().unwrap_or(&[]));
                self.images.insert(format!("logo:{domain}"), good.map(ImgState::Ready).unwrap_or(ImgState::Failed));
                continue;
            }
            self.images.insert(url, bytes.map(ImgState::Ready).unwrap_or(ImgState::Failed));
        }
        while let Some(r) = self.watched().or_else(|| self.rx.try_recv().ok()) {
            self.touched = true;
            self.busy = self.busy.saturating_sub(1);
            match r {
                NetResult::Received { sync, account } => {
                    // the inbox or the folder of sent mail
                    let f = sync.folder;
                    let acct = sync.acct;
                    let applied = std::time::Instant::now();
                    let batch_size = sync.new.len();
                    let last = sync.last;
                    // the first step brings new mail and recent changes; later steps older mail
                    let backfill = sync.flags.is_empty() && sync.window_from.is_none();
                    // the step that only brings Gmail's labels, right after the new mail
                    let labels_only = !sync.flags.is_empty() && sync.window_from.is_none();
                    let first_step = sync.window_from.is_some();
                    if f == Folder::Inbox {
                        self.prefetch_due = true;
                    }
                    if last {
                        self.receiving_left = self.receiving_left.saturating_sub(1);
                        if self.receiving_left == 0 {
                            self.receiving = false;
                        }
                    }
                    let quiet = if last { std::mem::take(&mut self.quiet_sync) } else { self.quiet_sync };
                    // an account removed (or changed) while it synced: its place may be another
                    // account's now, so nothing of it is taken in (the next sync starts afresh)
                    if !self.same_account(acct, &account) {
                        crate::diag::log("sync step of an account removed or changed meanwhile: dropped");
                        continue;
                    }
                    if !sync.full && self.sync_slot(acct, f).is_some_and(|s| s.uidvalidity != sync.state.uidvalidity) {
                        continue;
                    }
                    if !self.store.has_real_mail {
                        self.store.messages.retain(|m| !m.sample);
                        self.store.has_real_mail = true;
                        self.selected = None;
                    }
                    // A full download after the server renumbered its inbox: old numbers mean nothing now.
                    if sync.full {
                        for m in self.store.messages.iter_mut().filter(|m| m.folder == f && m.account == acct) {
                            m.uid = None;
                        }
                    }
                    let changes_waiting = !self.pending_ops.is_empty() || self.ops_running;
                    // (labels that couldn't be fetched come empty: nothing changed then)
                    if labels_only && !sync.labels.is_empty() {
                        // Gmail's labels of the window just synced (its read / flag state was the
                        // first step's: applied then, never again, as it may be older than a click
                        // since). With our own changes on their way, only messages without labels
                        // (the new ones) get theirs.
                        for m in self.store.messages.iter_mut().filter(|m| m.folder == f && m.account == acct) {
                            if m.uid.is_some_and(|u| sync.flags.contains_key(&u)) && (!changes_waiting || m.labels.is_empty()) {
                                m.labels = m.uid.and_then(|u| sync.labels.get(&u).cloned()).unwrap_or_default();
                            }
                        }
                    }
                    // Read / flag / tag changes made elsewhere (e.g. on the phone), unless our own
                    // changes are still on their way to the server.
                    if !backfill && !labels_only && !changes_waiting {
                        for m in self.store.messages.iter_mut().filter(|m| m.folder == f && m.account == acct) {
                            let Some(u) = m.uid else { continue };
                            if let Some((seen, flagged)) = sync.flags.get(&u) {
                                m.read = *seen;
                                m.flagged = *flagged;
                            }
                            if !sync.labels.is_empty() && sync.flags.contains_key(&u) {
                                m.labels = sync.labels.get(&u).cloned().unwrap_or_default();
                            }
                        }
                        // Gone from the server's inbox (deleted or archived elsewhere): remove here too.
                        if let Some(from) = sync.window_from {
                            let before = self.store.messages.len();
                            self.store.messages.retain(|m| {
                                !(m.folder == f && m.account == acct && m.uid.is_some_and(|u| u >= from && !sync.flags.contains_key(&u)))
                            });
                            if self.store.messages.len() != before && self.selected.is_some_and(|id| self.msg(id).is_none()) {
                                self.selected = None;
                            }
                        }
                    }
                    if acct as usize <= self.store.extra.len() {
                        *self.sync_slot(acct, f) = Some(sync.state);
                    }
                    let unfinished = self.sync_unfinished();
                    if last && unfinished {
                        // the sync stopped after its time limit: carry on in a few seconds (the
                        // short interval holds while anything is unfinished, see `sync_every`)
                        self.last_sync = self.clock() - self.sync_every() + 3.0;
                    }
                    // Finding messages already here: by server number, or by subject + sender + date.
                    // Looked up in a table instead of going through the whole mailbox each time.
                    let mut by_uid: HashMap<u32, usize> = HashMap::new();
                    for (i, x) in self.store.messages.iter().enumerate() {
                        if x.folder == f && x.account == acct {
                            if let Some(u) = x.uid {
                                by_uid.insert(u, i);
                            }
                        }
                    }
                    let mut by_key = copies_by_fingerprint(&self.store.messages, acct, f);
                    let mut added = 0;
                    // new unread mail in the inbox (not the first download, not older mail coming in)
                    let tell = f == Folder::Inbox && !backfill && !by_uid.is_empty();
                    let recent = Local::now().naive_local() - Duration::days(3);
                    let mut fresh: Vec<u64> = vec![];
                    for mut m in sync.new {
                        m.folder = f;
                        m.account = acct;
                        let key = copy_key(&m);
                        let found = m.uid.and_then(|u| by_uid.get(&u).copied()).or_else(|| {
                            if f == Folder::Sent {
                                by_key.get(&key).and_then(|v| take_sent_copy(&self.store.messages, v, &m))
                            } else {
                                by_key.get_mut(&key).and_then(|v| take_copy(&self.store.messages, v, &m))
                            }
                        });
                        let by_number = m.uid.is_some_and(|u| by_uid.contains_key(&u));
                        if let Some(i) = found {
                            let old = &mut self.store.messages[i];
                            // (the first step comes without labels: they follow in a step of their own)
                            if !first_step {
                                old.labels = m.labels.clone();
                            }
                            if old.folder == f {
                                old.uid = m.uid;
                                if let Some(u) = m.uid {
                                    by_uid.insert(u, i);
                                }
                            }
                            // (only the same message by its number: one matched by subject and date
                            // could be another one's results)
                            if by_number && old.auth.is_empty() && !m.auth.is_empty() {
                                old.auth = m.auth.clone();
                            }
                            if old.partial && !m.partial {
                                old.mail_id = m.mail_id;
                                old.wire_id = m.wire_id;
                                // the full version of a message that only had its header
                                old.body = m.body;
                                old.on_disk = false;
                                old.html_path = m.html_path;
                                old.inline = m.inline;
                                old.attachments = m.attachments;
                                old.attachment_files = m.attachment_files;
                                old.partial = false;
                                let oid = old.id;
                                self.unreadable_bodies.remove(&oid);
                                continue;
                            }
                            let attachments_added = old.attachment_files.len() < m.attachment_files.len();
                            if attachments_added {
                                old.attachments = m.attachments.clone();
                                old.attachment_files = m.attachment_files.clone();
                            }
                            if old.html_path.is_empty() && !m.html_path.is_empty() {
                                let oid = old.id;
                                old.html_path = m.html_path;
                                old.inline = m.inline;
                                self.mail_view.reload();
                                if self.html_cache.as_ref().map(|c| c.0) == Some(oid) {
                                    self.html_cache = None;
                                }
                            }
                        } else {
                            m.id = self.store.new_id();
                            let i = self.store.messages.len();
                            if let Some(u) = m.uid {
                                by_uid.insert(u, i);
                            } else {
                                by_key.entry(key).or_default().push(i);
                            }
                            if tell && !m.read && m.date >= recent {
                                fresh.push(m.id);
                            }
                            // an invitation to a meeting: into the calendar at once
                            let invite = Some(&m).filter(|m| m.folder == Folder::Inbox).and_then(|m| m.attachment_files.iter().find(|f| f.ends_with(".ics")).cloned());
                            self.store.messages.push(m);
                            if let Some(file) = invite {
                                self.invitation_to_calendar(&file);
                            }
                            added += 1;
                        }
                    }
                    if !fresh.is_empty() {
                        self.new_mail(fresh);
                    }
                    // older mail arrives quietly (the note in the left bar shows the progress)
                    if !backfill && f == Folder::Inbox {
                        if added > 0 {
                            self.set_status(crate::i18n::plural("core.sync.new_messages", added));
                        } else if !quiet && !labels_only {
                            self.set_status(t!("core.sync.up_to_date"));
                        }
                    }
                    if last || !backfill {
                        self.save_now = true;
                    }
                    crate::diag::took("app: add to mailbox", applied, format!("{batch_size} messages, {added} new, {} in total", self.store.messages.len()));
                    if self.selected.is_none() {
                        self.selected = self.visible_ids().first().copied();
                    }
                }
                NetResult::Full { acct, uid, folder, id, message } => {
                    let key = (acct, folder, uid);
                    // (cleared whatever the answer: a key left "on its way" would hold back the account's next batch)
                    self.prefetching.remove(&key);
                    self.fetching_full.remove(&key);
                    // (the next batch, or one held back by this download, can start once it is done)
                    self.prefetch_due = true;
                    // only the very message it was asked for, still waiting: one removed, renumbered
                    // (its number cleared), moved to another account's place or filled in by another
                    // answer meanwhile takes nothing (ids are never given twice)
                    if !self.msg(id).is_some_and(|x| x.partial && x.account == acct && x.folder == folder && x.uid == Some(uid)) {
                        continue;
                    }
                    // on screen (the reading pane or a window of its own), or fetched in the background
                    let shown = self.selected == Some(id) || self.readers.iter().any(|r| r.msg.id == id);
                    let m = match message {
                        Ok(m) => *m,
                        Err(error) => {
                            // kept as failed: the card says so instead of waiting; opening it tries again
                            self.fetching_full.insert(key, true);
                            let text = t!("core.sync.failed", what = t!("core.sync.what_receiving"), error = error).into_owned();
                            if shown {
                                self.set_status(text);
                            } else {
                                crate::diag::log(text);
                            }
                            continue;
                        }
                    };
                    if let Some(old) = self.msg_mut(id) {
                        let oid = old.id;
                        old.body = m.body;
                        // (the text now in memory is the one to save, not the empty one on disk)
                        old.on_disk = false;
                        old.html_path = m.html_path;
                        old.inline = m.inline;
                        old.attachments = m.attachments;
                        old.attachment_files = m.attachment_files;
                        old.partial = false;
                        old.mail_id = m.mail_id;
                        old.wire_id = m.wire_id;
                        self.unreadable_bodies.remove(&oid);
                        // (a conversation's card filled in leaves the open message's view as it is)
                        if self.selected == Some(oid) {
                            self.mail_view.reload();
                        }
                        if self.html_cache.as_ref().map(|c| c.0) == Some(oid) {
                            self.html_cache = None;
                        }
                        // (one fetched in the background waits for the regular save: a save per
                        // message would cost the screen ~60 ms each time)
                        self.save_now |= shown;
                        if let Some(m) = self.msg(oid) {
                            self.hub.update(m);
                        }
                        // a window opened while it came shows it too (its formatted view made again)
                        let waiting = |r: &ReaderWin| r.msg.id == oid;
                        if let Some(m) = self.readers.iter().any(waiting).then(|| self.msg(oid).cloned()).flatten() {
                            for r in self.readers.iter_mut().filter(|r| waiting(r)) {
                                (r.msg, r.web, r.failed, r.tries, r.last) = (m.clone(), None, false, 0, None);
                            }
                        }
                    }
                }
                NetResult::Copies { acct, account, found } => match found {
                    // (an account removed meanwhile: its place may be another account's now)
                    _ if !self.same_account(acct, &account) => {}
                    Ok(found) => {
                        // (only folders still numbered as when they were read: after the server
                        // renumbered one, its numbers name other messages)
                        let mut validity: HashMap<Folder, u32> = HashMap::new();
                        for f in [Folder::Inbox, Folder::Sent, Folder::Trash, Folder::Junk] {
                            if let Some(s) = *self.sync_slot(acct, f) {
                                validity.insert(f, s.uidvalidity);
                            }
                        }
                        let all_read = found.iter().all(|(f, v, _, _)| validity.get(f) == Some(v));
                        let found: HashMap<(Folder, u32), String> =
                            found.into_iter().filter(|(f, v, _, _)| validity.get(f) == Some(v)).map(|(f, _, uid, cc)| ((f, uid), cc)).collect();
                        for m in self.store.messages.iter_mut().filter(|m| m.account == acct && m.cc.is_empty()) {
                            if let Some(cc) = m.uid.and_then(|uid| found.get(&(m.folder, uid))) {
                                m.cc = cc.clone();
                            }
                        }
                        // (a folder renumbered meanwhile is asked for again at the next start)
                        if all_read {
                            let email = self.account_ref(acct).email.clone();
                            self.store.copies_read.push(email);
                        }
                        self.save_now = true;
                    }
                    // (asked again at the next start)
                    Err(e) => crate::diag::log(format!("copied people (DW) not read: {e}")),
                },
                NetResult::Sent { id, mail_id } => {
                    self.sending.remove(&id);
                    self.store.deliveries.remove(&id);
                    self.store.senders.remove(&id);
                    self.store.reply_headers.remove(&id);
                    self.store.native_sources.remove(&id);
                    self.track_save(id);
                    if let Some(m) = self.msg_mut(id) {
                        m.folder = Folder::Sent;
                        m.mail_id = mail_id;
                        m.wire_id = None;
                        m.date = Local::now().naive_local();
                    }
                    self.set_status(t!("core.sync.sent"));
                }
                NetResult::SendFailed { id, error, state } => {
                    use crate::model::Delivery;
                    self.sending.remove(&id);
                    if !self.msg(id).is_some_and(|m| m.folder == Folder::Outbox) { continue; }
                    self.store.deliveries.insert(id, state);
                    self.track_save(id);
                    self.set_status(match state {
                        Delivery::Review => t!("core.outbox.review"),
                        Delivery::Waiting(_) => t!("core.outbox.retry_later"),
                        Delivery::Failed => t!("core.outbox.error", error = error),
                    });
                }
                NetResult::Synced => {
                    self.ops_running = false;
                }
                NetResult::Failed { what, error, id } => {
                    if let Some(id) = id {
                        self.sending.remove(&id);
                    }
                    if what == "Synchronizacja" {
                        self.ops_running = false;
                    }
                    if what == "Receiving mail" {
                        self.receiving = false;
                        // an automatic check that fails (e.g. no internet) doesn't need a warning
                        if std::mem::take(&mut self.quiet_sync) {
                            continue;
                        }
                    }
                    let what = if what.starts_with("Sending") {
                        t!("core.sync.what_sending")
                    } else if what == "Synchronizacja" {
                        t!("core.sync.what_saving")
                    } else {
                        t!("core.sync.what_receiving")
                    };
                    let mut s = t!("core.sync.failed", what = what, error = error).into_owned();
                    if id.is_some() {
                        s.push_str(&t!("core.sync.stays_in_outbox"));
                    }
                    self.set_status(s);
                }
                NetResult::SignedIn(r) => {
                    if let Some(edit) = self.account_edit.take().filter(|a| !a.demo_name) {
                        self.store.account.display_name = edit.display_name;
                        self.store.account.demo_name = false;
                    }
                    let old_mailbox = net::account_id(&self.store.account);
                    self.sig_rx = None;
                    self.sig_seen = None;
                    self.sig_notice = None;
                    self.save_now = true;
                    self.signing_in = false;
                    let a = &mut self.store.account;
                    crate::signature::bind(a);
                    let demo_name = a.takes_google_name();
                    a.oauth_refresh_token = r.refresh_token;
                    a.oauth_scopes = r.scopes;
                    // without the id token the account kind stays as it was known
                    if !r.sub.is_empty() {
                        a.google_hd = Some(r.hd);
                        a.google_sub = r.sub;
                    }
                    // calendar and contacts read at once with the new permissions
                    self.gcal_last = -1e9;
                    self.book_last = -1e9;
                    self.book_said = None;
                    self.gcal_said = None;
                    if !r.email.is_empty() {
                        if !a.email.eq_ignore_ascii_case(&r.email) || (!a.signature_owner.is_empty() && !a.signature_owner.eq_ignore_ascii_case(&r.email)) {
                            a.signature_auto = true;
                            self.sig_edit = None;
                        }
                        a.email = r.email.clone();
                        a.username = r.email;
                    }
                    if !r.name.is_empty() && demo_name {
                        a.display_name = r.name;
                    }
                    let who = a.email.clone();
                    self.detach_changed_mailbox(0, &old_mailbox);
                    self.sign_in_error = None;
                    self.set_status(t!("core.sync.signed_in", who = who));
                    // Fetch mail straight away.
                    self.send_receive();
                    // the rules are read again with the new sign-in; a sender waiting for it is blocked now
                    self.rules = None;
                    let pending = std::mem::take(&mut self.rules_pending);
                    if !pending.is_empty() {
                        if crate::google::has_scope(&self.store.account, crate::google::SCOPE_RULES) {
                            self.rules_run(net::RuleChange::Block(pending));
                        } else {
                            self.set_status(t!("mail.rules.failed", e = t!("mail.rules.no_consent")));
                        }
                    }
                }
                NetResult::SignInFailed(e) => {
                    self.signing_in = false;
                    self.rules_pending.clear();
                    self.sign_in_error = Some(e.clone());
                    self.set_status(t!("core.sync.sign_in_failed", e = e));
                }
                NetResult::Rules { email, change, done, list } => {
                    self.rules_busy = false;
                    // signed in to another Google account meanwhile: the new one's rules are read instead
                    if !email.eq_ignore_ascii_case(&self.store.account.email) {
                        self.rules = None;
                        continue;
                    }
                    match (change, done) {
                        (net::RuleChange::Save(_), Err(e)) => {
                            // the editor stays open with what was typed
                            self.rule_edit_error = Some(e.clone());
                            self.set_status(t!("mail.rules.failed", e = e));
                        }
                        (_, Err(e)) => self.set_status(t!("mail.rules.failed", e = e)),
                        (net::RuleChange::Block(addrs), Ok(_)) => self.set_status(t!("mail.rules.blocked", addr = addrs.join(", "))),
                        (net::RuleChange::Delete(_), Ok(_)) => self.set_status(t!("mail.rules.deleted")),
                        (net::RuleChange::Save(form), Ok((n, apply_failed))) => {
                            // the rule is saved: the editor closes even if changing the old mail failed
                            self.rule_edit = None;
                            if let Some(e) = apply_failed {
                                self.set_status(t!("mail.rules.saved_apply_failed", e = e));
                            } else if form.apply {
                                self.set_status(crate::i18n::plural("mail.rules.saved_applied", n));
                                // the changed messages come back with the next sync
                                self.send_receive();
                            } else {
                                self.set_status(t!("mail.rules.saved"));
                            }
                        }
                        (net::RuleChange::None, Ok(_)) => {}
                    }
                    self.rules = Some(list);
                }
            }
        }
        // (after the whole sync, so its connections are closed before another opens; not when a
        // waiting connection's news is about to start one)
        if self.prefetch_due && !self.receiving && !self.watch_due {
            self.prefetch_due = false;
            self.prefetch_big();
        }
    }

    /// The inbox's big messages of the last week, stored with their header only, are downloaded
    /// in the background (newest first, a few per connection), so opening one doesn't wait for a
    /// sign-in and a download. One that failed is left to its opening, which tries again.
    fn prefetch_big(&mut self) {
        const DAYS: i64 = 7;
        const AT_ONCE: usize = 10;
        if self.read_only || self.shot.is_some() || std::env::var("POCZTA_OFFLINE").is_ok() {
            return;
        }
        let since = Local::now().naive_local() - Duration::days(DAYS);
        let mut wanted: HashMap<u32, Vec<(chrono::NaiveDateTime, u64, u32)>> = HashMap::new();
        for m in self.store.messages.iter().filter(|m| m.partial && m.folder == Folder::Inbox && m.date >= since) {
            if let Some(u) = m.uid.filter(|&u| !self.fetching_full.contains_key(&(m.account, Folder::Inbox, u))) {
                wanted.entry(m.account).or_default().push((m.date, m.id, u));
            }
        }
        for (acct, mut list) in wanted {
            // (one batch per account at a time: the next sync adds no second connection)
            let running = self.fetching_full.iter().any(|(&(a, f, _), &failed)| a == acct && f == Folder::Inbox && !failed);
            if running || acct as usize > self.store.extra.len() || !self.account_ref(acct).can_connect() {
                continue;
            }
            list.sort_unstable_by(|a, b| b.cmp(a));
            let batch: Vec<(u64, u32)> = list.into_iter().take(AT_ONCE).map(|(_, id, u)| (id, u)).collect();
            for &(_, u) in &batch {
                self.fetching_full.insert((acct, Folder::Inbox, u), false);
                self.prefetching.insert((acct, Folder::Inbox, u));
            }
            self.busy += batch.len();
            let validity = (*self.sync_slot(acct, Folder::Inbox)).map_or(0, |s| s.uidvalidity);
            net::fetch_full(self.account_for(acct), acct, batch, validity, Folder::Inbox, self.tx.clone(), self.ctx.clone());
        }
    }

    // ------------------------------------------------------------ top bar (one line)

    /// Takes in what the drawing thread finished: email pictures and link answers.
    pub(super) fn poll_email(&mut self) {
        let Some(engine) = &self.email_engine else { return };
        let mut drawn = vec![];
        let mut links = vec![];
        while let Ok(o) = engine.out.try_recv() {
            match o {
                crate::htmlview::Out::Drawn(d) => drawn.push(d),
                crate::htmlview::Out::Link { key, href, click } => links.push((key, href, click)),
            }
        }
        for d in drawn.into_iter().filter(|d| d.key == self.email_asked.0) {
            let strip_pts = |top: u32| Vec2::new(d.w as f32 / d.scale, (d.total - top).min(crate::htmlview::STRIP_PX) as f32 / d.scale);
            let count = d.total.div_ceil(crate::htmlview::STRIP_PX) as usize;
            // a new email (or a new height once pictures came in): the strips laid out afresh,
            // the ones already there stay until drawn again
            let fresh = self.email_pic.as_ref().is_none_or(|p| p.key != d.key);
            if fresh || self.email_pic.as_ref().is_some_and(|p| p.strips.len() != count || p.strips.first().is_some_and(|s| s.1.x != d.w as f32 / d.scale)) {
                let old: Vec<Option<egui::TextureHandle>> = if fresh { vec![] } else { self.email_pic.take().map(|p| p.strips.into_iter().map(|s| s.0).collect()).unwrap_or_default() };
                let strips = (0..count).map(|i| (old.get(i).cloned().flatten(), strip_pts(i as u32 * crate::htmlview::STRIP_PX))).collect();
                self.email_pic = Some(EmailPic { key: d.key, id: self.email_asked.1, strips, done: false });
            }
            let img = egui::ColorImage::from_rgba_premultiplied([d.w as usize, d.h as usize], &d.rgba);
            let tex = self.ctx.load_texture(format!("email-{}-{}", d.key, d.top), img, egui::TextureOptions::LINEAR);
            if let Some(p) = self.email_pic.as_mut() {
                let i = (d.top / crate::htmlview::STRIP_PX) as usize;
                if let Some(slot) = p.strips.get_mut(i) {
                    *slot = (Some(tex), strip_pts(d.top));
                }
                if d.top == 0 || d.done {
                    crate::diag::log(format!("email drawn{}: {} ms, {}x{} px", if d.top == 0 { " (first part)" } else { "" }, d.took_ms, d.w, d.total));
                }
                p.done = d.done;
            }
        }
        for (key, href, click) in links {
            if key != self.email_asked.0 {
                continue;
            }
            if click {
                if let Some(h) = href {
                    self.open_link(&h);
                }
            } else {
                self.email_hover = (key, href, self.clock());
            }
        }
    }
}

/// Each message as conversations are grouped: (sent by you, date, sender, recipients).
pub(super) type TopicInfo = HashMap<u64, (bool, NaiveDateTime, String, String)>;

/// The replies the autoresponder sent, which are not yours: n8n labels the message it answered
/// (`labeled`), and its reply is the first one sent to that sender up to half an hour after it
/// (it goes a minute or two later); only when there is none, one up to five minutes before it
/// (the sender's clock may be ahead).
pub(super) fn autoresponder_replies(map: &HashMap<String, Vec<u64>>, info: &TopicInfo, labeled: &std::collections::HashSet<u64>) -> std::collections::HashSet<u64> {
    let mut automatic = std::collections::HashSet::new();
    for ids in map.values() {
        for i in ids.iter().filter(|i| labeled.contains(*i)) {
            let Some((false, date, from, _)) = info.get(i) else { continue };
            if from.is_empty() {
                continue;
            }
            let reply = ids
                .iter()
                .filter_map(|s| info.get(s).map(|x| (*s, x)))
                .filter(|(s, x)| x.0 && !automatic.contains(s) && crate::phish::addressed_to(&x.3, from))
                .map(|(s, x)| (s, (x.1 - *date).num_seconds()))
                .filter(|(_, gap)| (-5 * 60..=30 * 60).contains(gap))
                .min_by_key(|(_, gap)| (*gap < 0, gap.abs()));
            if let Some((s, _)) = reply {
                automatic.insert(s);
            }
        }
    }
    automatic
}

/// What sync recognizes a message by when its server number is not known here: subject, sender, date.
pub(super) fn fingerprint(subject: &str, from: &str, date: &NaiveDateTime) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (subject, from, date).hash(&mut h);
    h.finish()
}

/// Only reconcile copies in the same mailbox and folder. A local move is
/// not proof that the server removed the source copy.
fn copy_key(m: &Message) -> u64 {
    m.mail_id.or(m.wire_id).map_or_else(|| fingerprint(&m.subject, &m.from_addr, &m.date), |id| id.get())
}

pub(super) fn copies_by_fingerprint(messages: &[Message], acct: u32, f: Folder) -> HashMap<u64, Vec<usize>> {
    let mut by_key: HashMap<u64, Vec<usize>> = HashMap::new();
    for (i, x) in messages.iter().enumerate() {
        if x.account == acct && x.folder == f && x.uid.is_none() {
            by_key.entry(copy_key(x)).or_default().push(i);
        }
    }
    by_key
}

fn same_recipients(a: &Message, b: &Message) -> bool {
    let addresses = |list: &str| {
        let mut keys: Vec<_> = net::recipient_mailboxes(list).ok()?.into_iter()
            .map(|recipient| (recipient.email.user().to_owned(), recipient.email.domain().to_ascii_lowercase())).collect();
        keys.sort_unstable();
        Some(keys)
    };
    addresses(&a.to).is_some_and(|keys| addresses(&b.to).as_ref() == Some(&keys))
        && addresses(&a.cc).is_some_and(|keys| addresses(&b.cc).as_ref() == Some(&keys))
}

/// A local SMTP copy and the provider's copy share a generated Message-ID.
/// Two full server copies must agree on all MIME bytes, even after renumbering.
fn same_identity(x: &Message, m: &Message) -> bool {
    if x.wire_id.is_some() {
        return !x.partial && !m.partial && x.wire_id == m.wire_id;
    }
    x.folder == m.folder && x.mail_id.is_some() && x.mail_id == m.mail_id
}

fn take_sent_copy(messages: &[Message], copies: &[usize], mail: &Message) -> Option<usize> {
    mail.uid?;
    let mut candidates = copies.iter().copied().filter(|&i| {
        let x = &messages[i];
        x.folder == Folder::Sent && x.account == mail.account && x.uid.is_none()
            && same_identity(x, mail) && x.from_addr.eq_ignore_ascii_case(&mail.from_addr)
            && x.subject.trim() == mail.subject.trim() && same_recipients(x, mail)
    });
    let index = candidates.next()?;
    candidates.next().is_none().then_some(index)
}

/// Even the last remaining candidate must agree with the available content.
pub(super) fn take_copy(messages: &[Message], copies: &mut Vec<usize>, m: &Message) -> Option<usize> {
    copies.retain(|&i| messages[i].uid.is_none());
    let mut matching = copies.iter().enumerate().filter(|&(_, &i)| {
        let x = &messages[i];
        if !x.from_addr.eq_ignore_ascii_case(&m.from_addr) || x.subject.trim() != m.subject.trim() { return false; }
        if x.partial || m.partial || (x.wire_id.is_none() && x.mail_id.is_some()) {
            return same_identity(x, m) && same_recipients(x, m);
        }
        if x.attachments != m.attachments || x.html_path != m.html_path
            || x.inline != m.inline || x.attachment_files != m.attachment_files || !same_recipients(x, m) {
            return false;
        }
        // Never infer identity from a truncated preview. A move preserves the MIME bytes.
        if x.wire_id.is_some() || x.partial || x.on_disk || m.on_disk {
            return x.wire_id.is_some() && x.wire_id == m.wire_id;
        }
        !x.body.is_empty() && x.body.lines().eq(m.body.lines())
    });
    let (k, _) = matching.next()?;
    if matching.next().is_some() { return None; }
    Some(copies.swap_remove(k))
}

#[test]
fn sent_uid_matches_recipients_and_complete_unique_content() {
    let raw = b"From: a@example.org\r\nTo: b@example.org\r\nMessage-ID: <1234@poczta.invalid>\r\nSubject: report\r\n\r\n";
    let mut header = net::parse(raw, false, false).unwrap();
    header.partial = true;
    header.uid = Some(42);
    header.folder = Folder::Trash;
    let mut bytes = raw.to_vec();
    bytes.resize(525_000, b'x');
    let mut full = net::parse(&bytes, false, false).unwrap();
    full.folder = Folder::Trash;
    assert_ne!(header.wire_id, full.wire_id);
    assert!(full.mail_id.is_some());
    assert_eq!(take_copy(std::slice::from_ref(&full), &mut vec![0], &header), None);
    assert!(!same_identity(&full, &header));
    assert!(!same_identity(&header, &header));
    let other_raw = [b"Date: Sat, 19 Dec 2026 10:00:00 +0000\r\n".as_slice(), raw].concat();
    let mut different = net::parse(&other_raw, false, false).unwrap();
    different.partial = true;
    different.folder = Folder::Inbox;
    different.uid = Some(5);
    let index = copies_by_fingerprint(std::slice::from_ref(&full), 0, Folder::Inbox);
    assert!(!index.contains_key(&copy_key(&different)));
    assert!(!index.contains_key(&copy_key(&full)));
    full.folder = Folder::Sent;
    full.wire_id = None;
    full.attachment_files.push("outgoing-files/report.pdf".into());
    let mut fetched = net::parse(&bytes, false, false).unwrap();
    fetched.folder = Folder::Trash;
    fetched.uid = Some(12);
    fetched.date += Duration::minutes(1);
    fetched.attachment_files.push("cache/report.pdf".into());
    assert_eq!(copy_key(&full), copy_key(&fetched));
    assert_eq!(take_copy(std::slice::from_ref(&full), &mut vec![0], &fetched), None);
    full.folder = Folder::Trash;
    assert_eq!(take_copy(std::slice::from_ref(&full), &mut vec![0], &fetched), Some(0));
    fetched.folder = Folder::Inbox;
    assert_eq!(take_copy(std::slice::from_ref(&full), &mut vec![0], &fetched), None);
    full.folder = Folder::Sent;
    header.folder = Folder::Sent;
    assert_eq!(take_sent_copy(&[full], &[0], &header), Some(0));
    let sent = |to: &str, cc: &str| Message {
        folder: Folder::Sent, from_addr: "me@example.org".into(), subject: "Invoice".into(),
        body: "Same text".into(), to: to.into(), cc: cc.into(), wire_id: std::num::NonZeroU64::new(1),
        mail_id: std::num::NonZeroU64::new(3), ..Message::blank()
    };
    let a = sent("a@example.org", "copy@example.org");
    let b = sent("b@example.org", "copy@example.org");
    let mut fetched_b = b.clone();
    fetched_b.uid = Some(2);
    fetched_b.date += Duration::seconds(3);
    assert_eq!(take_sent_copy(&[a.clone(), b.clone()], &[0, 1], &fetched_b), Some(1));
    assert_eq!(take_sent_copy(&[a.clone(), b.clone(), b.clone()], &[0, 1, 2], &fetched_b), None);
    let b_on_disk = Message { on_disk: true, ..b.clone() };
    for order in [[0, 1], [1, 0]] {
        assert_eq!(take_sent_copy(&[b_on_disk.clone(), b.clone()], &order, &fetched_b), None);
    }
    assert_eq!(take_sent_copy(std::slice::from_ref(&b_on_disk), &[0], &fetched_b), Some(0));
    let other = Message { wire_id: std::num::NonZeroU64::new(2), ..b.clone() };
    assert_eq!(take_sent_copy(std::slice::from_ref(&other), &[0], &fetched_b), None);
    for order in [[0, 1], [1, 0]] {
        assert_eq!(take_sent_copy(&[other.clone(), b_on_disk.clone()], &order, &fetched_b), Some(1));
    }
    let header = Message { partial: true, body: String::new(), uid: Some(5), ..other };
    assert_eq!(take_copy(&[b_on_disk], &mut vec![0], &header), None);
    assert_eq!(take_copy(&[a], &mut vec![0], &fetched_b), None);
    assert_eq!(take_copy(&[b.clone(), b.clone()], &mut vec![0, 1], &fetched_b), None);

    fetched_b.body = "Different text".into();
    fetched_b.wire_id = std::num::NonZeroU64::new(5);
    assert_eq!(take_sent_copy(std::slice::from_ref(&b), &[0], &fetched_b), None);
    fetched_b.body.clone_from(&b.body);
    fetched_b.wire_id = b.wire_id;
    fetched_b.cc = "other@example.org".into();
    assert_eq!(take_sent_copy(&[b], &[0], &fetched_b), None);
}

/// After reading the mailbox: the saved password back in memory, and message texts that older
/// versions kept in separate files.
pub(super) fn prepare_store(store: &mut Store) -> bool {
    let mut complete = true;
    if store.account.password.is_empty() {
        if let Some(p) = crate::secret::unprotect(&store.account.password_saved) {
            store.account.password = p;
        }
    }
    for x in store.extra.iter_mut() {
        if x.account.password.is_empty() {
            if let Some(p) = crate::secret::unprotect(&x.account.password_saved) {
                x.account.password = p;
            }
        }
    }
    for m in store.messages.iter_mut() {
        if m.folder == Folder::Outbox {
            store.deliveries.entry(m.id).or_insert(crate::model::Delivery::Review);
        }
        if !m.on_disk && m.body.is_empty() && !m.body_path.is_empty() {
            match std::fs::read_to_string(&m.body_path) {
                Ok(text) => m.body = text,
                Err(_) => {
                    m.on_disk = true;
                    complete = false;
                }
            }
        }
    }
    complete
}

#[test]
fn legacy_draft_migration_requires_readable_text() {
    let path = std::env::temp_dir().join(format!("legacy-{:016x}.txt", getrandom::u64().unwrap()));
    let mut store = Store::empty();
    let mut draft = Message::blank();
    draft.folder = Folder::Drafts;
    draft.body_path = path.to_string_lossy().into_owned();
    store.messages.push(draft);
    let mut unavailable = store.clone();
    assert!(!prepare_store(&mut unavailable));
    assert!(unavailable.messages[0].on_disk);
    std::fs::write(&path, "").unwrap();
    assert!(prepare_store(&mut store));
    assert!(!store.messages[0].on_disk);
    std::fs::remove_file(path).unwrap();
}

/// The mailbox being read from disk: first its newest messages, then the database and all
/// that was in it.
pub enum Loaded {
    Newest(Store, crate::db::TextReader),
    All(Option<crate::db::Db>, Option<Store>, Option<Vec<crate::search::Entry>>, bool),
}
pub type Loading = Receiver<Loaded>;

/// What tells one account's waiting connection from another's: where and how it signs in.
fn watch_key(a: &crate::model::Account) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (&a.password, &a.oauth_refresh_token).hash(&mut h);
    format!("{}|{}|{}|{}|{:x}", a.username, a.imap_host, a.imap_port, a.use_oauth, h.finish())
}

/// How many of the newest messages are shown while the rest is read.
const NEWEST: usize = 500;

/// Starts reading the mailbox in the background. Called as early as possible (before the
/// window is even made), so the mail is ready about when the window is.
pub fn start_loading() -> Loading {
    let (ltx, lrx) = channel();
    std::thread::spawn(move || {
        let t = std::time::Instant::now();
        let mut db = crate::db::Db::open().map_err(|e| crate::diag::log(format!("database error: {e}"))).ok();
        crate::diag::took("  database: opened", t, "");
        if let Some((s, reader)) = db.as_ref().and_then(|d| Some((d.newest(NEWEST)?, d.reader()))) {
            crate::diag::took("  database: newest messages read", t, "");
            let _ = ltx.send(Loaded::Newest(s, reader));
        }
        let mut store = db.as_mut().and_then(|d| d.load());
        let incomplete = db.as_ref().is_some_and(|db| match &store {
            Some(mail) => !db.all_rows_loaded(mail.messages.len()),
            None => !matches!(db.is_empty(), Ok(true)),
        });
        if incomplete {
            crate::diag::log("incomplete mailbox: writes disabled");
        } else if let (Some(database), Some(mail)) = (&mut db, &mut store) {
            if let Err(e) = database.begin_session(mail) {
                crate::diag::log(format!("queue: cannot begin session: {e}"));
                database.session_failed = true;
                for state in mail.deliveries.values_mut() {
                    if matches!(state, crate::model::Delivery::Waiting(_)) { *state = crate::model::Delivery::Review; }
                }
            }
        }
        if let (Some(db), Some(store)) = (&db, &store) {
            if db.all_rows_loaded(store.messages.len()) {
                super::outbox::clean_snapshots(&crate::db::path().with_file_name("outgoing-files"), &store.messages);
            }
        }
        if let Some(s) = store.as_mut() {
            prepare_store(s);
        }
        crate::diag::took("startup: read the mailbox", t, format!("{} messages", store.as_ref().map(|s| s.messages.len()).unwrap_or(0)));
        crate::diag::mem("mailbox read, before the copy for search");
        // the search index needs its own copy of the texts: made here, off the window's thread
        let t = std::time::Instant::now();
        let entries = store.as_ref().map(|s| crate::finder::entries(&s.messages));
        crate::diag::took("startup: texts for search copied", t, "");
        crate::diag::mem("after reading the mailbox");
        let _ = ltx.send(Loaded::All(db, store, entries, incomplete));
    });
    lrx
}
