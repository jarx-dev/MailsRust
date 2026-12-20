use super::*;

pub(super) enum Action {
    /// The person opened the message (click or arrow keys): it counts as read.
    Select(u64),
    /// Shown without the person asking (e.g. the first message of a folder): stays unread.
    Show(u64),
    /// Open the message in a window of its own (double click).
    OpenWindow(u64),
    /// Share the email over Tailscale and copy a link for an AI agent.
    CopyForAi(u64),
    /// Copy the whole email as text for pasting into an AI chat.
    CopyTextForAi(u64),
    StopAiSharing,
    Reply(u64, bool),
    Forward(u64),
    Delete(u64),
    Move(u64, Folder),
    SetRead(u64, bool),
    /// every unread message of (an account, a folder) marked read; None: every account /
    /// every folder but the bin and spam ("Nieprzeczytane")
    MarkAllRead(Option<u32>, Option<Folder>),
    ToggleFlag(u64),
    EditDraft(u64),
    /// a message sent before, opened for sending again (it can be changed first)
    SendAgain(u64),
    /// a received message translated into Polish by AI (or back to the original)
    Translate(u64),
    /// a received message checked by AI for phishing (`crate::phish`)
    CheckPhishing(u64),
    /// marked as needing no reply (or back), for the list without replies
    NoReplyNeeded(u64, bool),
    NewMessage,
    SendReceive,
    OpenAttachment(u64, usize),
    /// shown in a window of the app (PDF, pictures, text)
    PreviewAttachment(u64, usize),
    SaveAttachment(u64, usize),
    AddTag(u64, String),
    RemoveTag(u64, String),
    /// a Gmail rule sending this sender's mail to the bin from now on (main account)
    BlockSender(String),
}

fn reply_copies(m: &Message, me: &str, to: &str) -> String {
    let mut recipients = std::collections::HashSet::from([me.to_lowercase(), m.from_addr.to_lowercase()]);
    recipients.extend(crate::model::people_in(to).into_iter().map(|(_, a)| a.to_lowercase()));
    [&m.to, &m.cc].into_iter().flat_map(|list| crate::model::people_in(list))
        .map(|(_, address)| address)
        .filter(|a| !a.is_empty() && recipients.insert(a.to_lowercase()))
        .collect::<Vec<_>>().join(", ")
}

#[test]
fn reply_copies_preserve_full_addresses_and_quoted_names() {
    let mut m = Message::blank();
    m.to = "ann@example.org".into();
    m.cc = r#""Doe, Jane" <j@example.org>; n@example.org, N@example.org, me@example.org"#.into();
    assert_eq!(reply_copies(&m, "me@example.org", &m.to), "j@example.org, n@example.org");
}

impl MailApp {
    /// Who a reply goes to and its subject: (to, copies, subject). With `all`, everyone else on
    /// the message is copied too (not the account it came to).
    pub(super) fn reply_heads(&self, m: &Message, all: bool) -> (String, String, String) {
        // (the address of the account the message came to)
        let me = self.account_ref(m.account).email.to_lowercase();
        let to = if m.folder == Folder::Sent {
            m.to.clone()
        } else {
            crate::net::mailbox_text(&m.from_name, &m.from_addr)
        };
        let cc = if all {
            reply_copies(m, &me, &to)
        } else {
            String::new()
        };
        let subj = if m.subject.to_lowercase().starts_with("re:") { m.subject.clone() } else { format!("Re: {}", m.subject) };
        (to, cc, subj)
    }

    pub(super) fn editing_draft(&self, id: u64) -> bool {
        self.composers.iter().any(|c| c.draft_id == Some(id))
    }

    pub(super) fn edit_draft(&mut self, id: u64) -> bool {
        if let Some(existing) = self.composers.iter().find(|c| c.draft_id == Some(id)) {
            if !crate::unseen() {
                let viewport = egui::ViewportId::from_hash_of(("compose", existing.key));
                self.ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Minimized(false));
                self.ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            }
            return true;
        }
        if self.preview.is_some() || !self.compose_body_ready(id) { return false; }
        let Some(m) = self.msg(id).filter(|m| m.folder == Folder::Drafts).cloned() else { return false };
        self.compose_account = m.account;
        self.open_composer(m.to, m.cc, m.subject, m.body, Some(id), None);
        let Some(c) = self.composers.last_mut().filter(|c| c.draft_id == Some(id)) else { return false };
        c.images = m.inline;
        if m.ai { c.error = Some(t!("compose.window.ai_draft").into_owned()); }
        true
    }

    pub(super) fn apply_actions(&mut self) {
        // only the newest messages are in yet (the window is just to look at): nothing is done
        // on this partial copy, it would be lost when the whole mailbox takes its place
        if self.preview.is_some() {
            self.actions.clear();
            return;
        }
        let actions = std::mem::take(&mut self.actions);
        let manual_unread: Vec<_> = actions.iter().filter_map(|a| match a {
            Action::SetRead(id, false) => Some(*id),
            _ => None,
        }).collect();
        for a in actions {
            // an action may have changed messages: look again
            self.touched = true;
            self.refresh_caches();
            match a {
                Action::Select(id) | Action::Show(id) => {
                    self.trim_pictures();
                    // the message read until now gives its text back to the disk
                    if let Some(prev) = self.selected.filter(|p| *p != id) {
                        if let (Some(db), Some(i)) = (self.db.as_ref(), self.index.get(&prev).copied()) {
                            if let Some(m) = self.store.messages.get_mut(i).filter(|m| m.id == prev) {
                                db.release(m);
                            }
                        }
                    }
                    self.ensure_body(id);
                    self.selected = Some(id);
                    let opened = matches!(a, Action::Select(_));
                    let was_unread = self.msg(id).is_some_and(|m| !m.read && !m.on_disk && !m.partial);
                    if opened && was_unread {
                        if let Some(m) = self.msg_mut(id) {
                            m.read = true;
                        }
                        self.queue_op(id, |uid| net::Op::Seen { uid, on: true });
                    }
                    self.fetch_full_if_partial(id, true);
                }
                Action::OpenWindow(id) => {
                    if let Some(r) = self.readers.iter().find(|r| r.msg.id == id) {
                        // already open: brought to the front (not in a test run, see show_window)
                        if !crate::unseen() {
                            self.ctx.send_viewport_cmd_to(egui::ViewportId::from_hash_of(("reader", r.key)), egui::ViewportCommand::Focus);
                        }
                    } else {
                        self.ensure_body(id);
                        if let Some(m) = self.msg(id).cloned() {
                            let key = self.next_key;
                            self.next_key += 1;
                            self.readers.push(ReaderWin { key, msg: m, web: None, failed: false, tries: 0, last: None });
                        }
                        self.fetch_full_if_partial(id, true);
                    }
                }
                Action::CopyForAi(id) => {
                    self.ensure_body(id);
                    self.copy_for_ai(id)
                }
                Action::CopyTextForAi(id) => {
                    self.ensure_body(id);
                    if let Some(m) = self.msg(id) {
                        self.ctx.copy_text(crate::share::Shared::of(m).plain());
                        self.flash(&t!("ui.actions.text_copied_flash"));
                        self.set_status(t!("ui.actions.text_copied"));
                    }
                }
                Action::StopAiSharing => {
                    self.hub.clear();
                    self.prefs.ai_shares.clear();
                    self.save_now = true;
                    self.set_status(t!("ui.actions.ai_links_off"));
                }
                Action::AddTag(id, tag) => {
                    let tag = tag.trim().to_string();
                    if tag.is_empty() {
                        continue;
                    }
                    let added = self.msg_mut(id).map(|m| {
                        if m.labels.contains(&tag) {
                            false
                        } else {
                            m.labels.push(tag.clone());
                            true
                        }
                    });
                    if added == Some(true) {
                        let t = tag.clone();
                        self.queue_op(id, move |uid| net::Op::Label { uid, label: t, add: true });
                    }
                }
                Action::RemoveTag(id, tag) => {
                    let next = self.neighbour(id);
                    let listed = self.visible_ids().contains(&id);
                    let removed = self.msg_mut(id).map(|m| {
                        let before = m.labels.len();
                        m.labels.retain(|l| *l != tag);
                        before != m.labels.len()
                    });
                    if removed == Some(true) {
                        let t = tag.clone();
                        self.queue_op(id, move |uid| net::Op::Label { uid, label: t, add: false });
                        // gone from the tag's list: the next one of it is shown, like after moving
                        if listed && self.selected == Some(id) {
                            self.touched = true;
                            self.refresh_caches();
                            if !self.visible_ids().contains(&id) {
                                self.go_to_neighbour(next);
                            }
                        }
                    }
                }
                Action::Reply(id, all) => {
                    if !self.compose_body_ready(id) { continue; }
                    if let Some(m) = self.msg(id).cloned() {
                        let (to, cc, subj) = self.reply_heads(&m, all);
                        self.compose_account = m.account;
                        self.open_composer(to, cc, subj, String::new(), None, Some(Original::from(&m, false)));
                    }
                }
                Action::Forward(id) => {
                    if !self.compose_body_ready(id) { continue; }
                    if let Some(m) = self.msg(id).cloned() {
                        let orig = Original::from(&m, true);
                        self.compose_account = m.account;
                        self.open_composer(String::new(), String::new(), format!("Fwd: {}", m.subject), String::new(), None, Some(orig));
                    }
                }
                Action::Delete(id) => {
                    if self.sending.contains(&id) || self.editing_draft(id) { continue; }
                    if self.delivery_locked(id) { self.set_status(t!("core.outbox.no_save")); continue; }
                    let cancelling = self.cancel_delivery(id);
                    // the next message of the list (or the one before, at its end): chosen now, from
                    // the list as it is before the message goes
                    let next = self.neighbour(id);
                    let in_trash = self.msg(id).map(|m| m.folder == Folder::Trash).unwrap_or(false);
                    if in_trash {
                        // deleted for good, also on the server
                        self.queue_op(id, |uid| net::Op::Expunge { uid });
                        self.store.messages.retain(|m| m.id != id);
                        self.store.reply_headers.remove(&id);
                        self.store.native_sources.remove(&id);
                        self.set_status(t!("ui.actions.deleted_forever"));
                    } else {
                        // also into the server's Trash (Gmail: Kosz)
                        let queued = self.pending_ops.len();
                        self.queue_op(id, |uid| net::Op::Trash { uid });
                        // a sync right after the move gives it its number in the bin, so it can
                        // be restored at once (until then the server could not follow a restore)
                        self.watch_due |= self.pending_ops.len() > queued;
                        if let Some(m) = self.msg_mut(id) {
                            m.folder = Folder::Trash;
                            m.uid = None;
                        }
                        if !cancelling { self.set_status(t!("ui.actions.to_trash")); }
                    }
                    if self.selected == Some(id) {
                        self.go_to_neighbour(next);
                    }
                }
                Action::Move(id, f) => {
                    if !self.can_move_mail(id, f) { continue; }
                    let cancelling = self.cancel_delivery(id);
                    // Out of the bin while the server's answer is on its way (the move into the
                    // bin, or the sync that finds it there): moved here alone, it would stay in the
                    // server's bin and come back with that sync. Otherwise (the move never reached
                    // the server, a message of this computer only) the local move is right.
                    let waiting = (self.watch_due && self.can_connect()) || self.receiving || self.ops_running || !self.pending_ops.is_empty();
                    if f == Folder::Inbox && self.msg(id).is_some_and(|m| matches!(m.folder, Folder::Trash | Folder::Junk)
                        && m.uid.is_none() && waiting && self.account_ref(m.account).can_connect()) {
                        self.set_status(t!("ui.actions.restore_wait"));
                        self.watch_due = true;
                        continue;
                    }
                    let next = self.neighbour(id);
                    // (one opened from outside the list, e.g. from a conversation, stays open)
                    let leaves = self.msg(id).is_some_and(|m| m.folder != f) && self.visible_ids().contains(&id);
                    let from = self.msg(id).map(|m| m.folder);
                    let queued = self.pending_ops.len();
                    match (from, f) {
                        (Some(a), b) if a == b => {}
                        (_, Folder::Trash) => self.queue_op(id, |uid| net::Op::Trash { uid }),
                        (_, Folder::Junk) => self.queue_op(id, |uid| net::Op::Junk { uid }),
                        (Some(Folder::Inbox), Folder::Archive) => self.queue_op(id, |uid| net::Op::Archive { uid }),
                        // out of the bin or spam, back into the inbox
                        (Some(Folder::Trash | Folder::Junk), Folder::Inbox) => self.queue_op(id, |uid| net::Op::ToInbox { uid }),
                        _ => {}
                    }
                    // (the new folder's number comes with a sync right after, as after deleting)
                    self.watch_due |= self.pending_ops.len() > queued;
                    if let Some(m) = self.msg_mut(id) {
                        if m.folder != f {
                            // its number belonged to the old folder; the sync finds it again
                            m.uid = None;
                        }
                        m.folder = f;
                    }
                    if f == Folder::Inbox && matches!(from, Some(Folder::Trash | Folder::Junk)) && self.pending_ops.len() == queued
                        && self.msg(id).is_some_and(|m| m.wire_id.is_some() || m.mail_id.is_some() || self.account_ref(m.account).is_configured()) {
                        self.set_status(t!("ui.actions.restore_local"));
                    } else if !cancelling {
                        self.set_status(t!("ui.actions.moved_to", folder = f.name()));
                    }
                    // moved out of the list: the next one is shown, like after deleting
                    if leaves && self.selected == Some(id) {
                        self.touched = true;
                        self.refresh_caches();
                        if !self.visible_ids().contains(&id) {
                            self.go_to_neighbour(next);
                        }
                    }
                }
                Action::BlockSender(addr) => {
                    if crate::google::has_scope(&self.store.account, crate::google::SCOPE_RULES) {
                        self.rules_run(net::RuleChange::Block(vec![addr]));
                        self.set_status(t!("mail.rules.saving"));
                    } else {
                        // the rule is made when the sign-in allowing it comes back (one sign-in for several)
                        if !self.rules_pending.contains(&addr) {
                            self.rules_pending.push(addr);
                        }
                        if !self.signing_in {
                            self.rules_sign_in();
                        }
                    }
                }
                Action::MarkAllRead(acct, folder) => {
                    let ids: Vec<u64> = self
                        .store
                        .messages
                        .iter()
                        .filter(|m| !m.read && acct.is_none_or(|a| m.account == a))
                        .filter(|m| match folder {
                            Some(f) => m.folder == f,
                            None => !matches!(m.folder, Folder::Trash | Folder::Junk),
                        })
                        .map(|m| m.id)
                        .collect();
                    for id in &ids {
                        if let Some(m) = self.msg_mut(*id) {
                            m.read = true;
                        }
                        // (on the server too)
                        self.queue_op(*id, |uid| net::Op::Seen { uid, on: true });
                    }
                    self.save_now = true;
                    self.set_status(t!("ui.actions.marked_read", n = ids.len()));
                }
                Action::SetRead(id, r) => {
                    if r && manual_unread.contains(&id) { continue; }
                    if let Some(m) = self.msg_mut(id) {
                        m.read = r;
                    }
                    if !r {
                        if let Some(pending) = self.thread_unfolded.get_mut(&id) { *pending = false; }
                        if self.selected == Some(id) {
                            self.read_timer = Some((id, self.clock(), true));
                        }
                    }
                    self.queue_op(id, move |uid| net::Op::Seen { uid, on: r });
                }
                Action::ToggleFlag(id) => {
                    let mut on = false;
                    if let Some(m) = self.msg_mut(id) {
                        m.flagged = !m.flagged;
                        on = m.flagged;
                    }
                    self.queue_op(id, move |uid| net::Op::Flagged { uid, on });
                }
                Action::EditDraft(id) => {
                    self.edit_draft(id);
                }
                Action::SendAgain(id) => {
                    if !self.can_send_again(id) || !self.compose_body_ready(id) { continue; }
                    if let Some(m) = self.msg(id).cloned() {
                        // the message as it was sent: its formatted text with pictures, signature and
                        // all, and its attached files
                        let html = (!m.html_path.is_empty())
                            .then(|| std::fs::read_to_string(&m.html_path).ok())
                            .flatten()
                            .map(|h| super::compose::unverified_html(&crate::compose_view::show_cids(&crate::compose_view::body_of(&h), &m.inline)))
                            // a plain message as it was (its signature is already in the text)
                            .or_else(|| Some(super::compose::plain_editor_content(&m.body)));
                        self.compose_start = html;
                        self.compose_account = m.account;
                        self.open_composer(m.to.clone(), m.cc.clone(), m.subject.clone(), m.body.clone(), None, None);
                        self.compose_start = None;
                        if let Some(c) = self.composers.last_mut() {
                            c.images = m.inline.clone();
                            // the text already has its signature: none added when sending
                            c.signature = false;
                            c.files = m.attachment_files.clone();
                            c.start_signature = c.signature;
                            c.start_files.clone_from(&c.files);
                        }
                    }
                }
                Action::Translate(id) => {
                    if self.translations.contains_key(&id) {
                        // already translated: switch between the translation and the original
                        if !self.show_translated.remove(&id) {
                            self.show_translated.insert(id);
                        }
                        self.mail_view.reload();
                        continue;
                    }
                    if self.translating.contains_key(&id) {
                        continue;
                    }
                    self.ensure_body(id);
                    let Some(m) = self.msg(id).cloned() else { continue };
                    let html = (!m.html_path.is_empty()).then(|| std::fs::read_to_string(&m.html_path).ok()).flatten();
                    let text = m.body.clone();
                    let (tx, rx) = channel();
                    let ctx = self.ctx.clone();
                    // the language when asked: every part goes into it (a switch meanwhile drops the job, see set_lang)
                    let pl = crate::i18n::is_pl();
                    std::thread::spawn(move || {
                        let _ = tx.send(crate::translate::translate_email(&crate::ai::load(), html, &text, pl));
                        ctx.request_repaint();
                    });
                    self.translating.insert(id, rx);
                    self.translate_error = None;
                }
                Action::CheckPhishing(id) => {
                    if self.phish_checking.contains_key(&id) {
                        continue;
                    }
                    self.ensure_body(id);
                    let Some(mut m) = self.msg(id).cloned() else { continue };
                    if m.partial {
                        // only the header is here: the whole message is fetched first and the
                        // person asks again once it is in; when it cannot be had (spam, the bin,
                        // offline, or a try that already failed) what there is gets judged
                        let key = m.uid.map(|u| (m.account, m.folder, u));
                        let failed_before = key.is_some_and(|k| self.fetching_full.get(&k) == Some(&true));
                        if !failed_before {
                            self.fetch_full_if_partial(id, true);
                        }
                        if key.is_some_and(|k| self.fetching_full.get(&k) == Some(&false)) {
                            self.set_status(t!("mail.reading.downloading_full"));
                            continue;
                        }
                    }
                    // (a .eml file's own Authentication-Results were not written by our server)
                    if m.id >= FILE_IDS {
                        m.auth.clear();
                    }
                    let html_path = m.html_path.clone();
                    // the header from the server (the checks of older mail, Reply-To, Return-Path)
                    let acc = m.uid.filter(|_| m.folder == Folder::Inbox && m.id < FILE_IDS).map(|uid| (self.account_for(m.account), uid));
                    let own = self.my_addresses(&m);
                    let links = self.links_elsewhere.get(&id).cloned().unwrap_or_default();
                    let (tx, rx) = channel();
                    let ctx = self.ctx.clone();
                    let pl = crate::i18n::is_pl();
                    std::thread::spawn(move || {
                        let html = (!html_path.is_empty()).then(|| std::fs::read_to_string(&html_path).ok()).flatten();
                        let head = acc.and_then(|(a, uid)| crate::net::fetch_header(&a, uid).map_err(|e| crate::diag::log(format!("phishing check: no header ({e})"))).ok());
                        let _ = tx.send(crate::phish::check(&crate::ai::load(), &m, head, html, &own, &links, pl));
                        ctx.request_repaint();
                    });
                    self.phish_checking.insert(id, rx);
                }
                Action::NoReplyNeeded(id, on) => {
                    // the message to show next in the list without replies (worked out while it is still there)
                    let next = (on && self.view == MailView::NoReply && self.selected == Some(id))
                        .then(|| {
                            let ids = self.visible_ids();
                            ids.iter().position(|x| *x == id).and_then(|p| ids.get(p + 1).or_else(|| p.checked_sub(1).and_then(|q| ids.get(q)))).copied()
                        })
                        .flatten();
                    self.prefs.no_reply_needed.retain(|x| *x != id);
                    if on {
                        self.prefs.no_reply_needed.push(id);
                        if self.view == MailView::NoReply && self.selected == Some(id) {
                            self.selected = next;
                        }
                    }
                    self.touched = true;
                    self.save_now = true;
                    self.set_status(if on { t!("ui.actions.no_reply_needed") } else { t!("ui.actions.reply_needed") });
                }
                Action::NewMessage => {
                    // a new message goes from the account whose folders are shown
                    self.compose_account = self.view_account;
                    self.open_composer(String::new(), String::new(), String::new(), String::new(), None, None)
                }
                Action::SendReceive => {
                    // asked for by the person: always show it
                    self.quiet_sync = false;
                    self.send_receive();
                }
                Action::PreviewAttachment(id, i) => {
                    let Some(m) = self.msg(id) else { continue };
                    let name = safe_name(&m.attachments.get(i).cloned().unwrap_or_else(|| t!("misc.chat.attachment").into_owned()));
                    let Some(src) = m.attachment_files.get(i).filter(|f| std::path::Path::new(f).exists()).cloned() else {
                        self.set_status(t!("ui.actions.attachment_missing"));
                        continue;
                    };
                    // a copy with its real name (the viewer and "Otwórz w programie" use it)
                    let Ok(dest) = copy_for_preview(src.as_ref(), name.as_ref()) else {
                        self.set_status(t!("ui.actions.open_failed"));
                        continue;
                    };
                    let key = self.next_key;
                    self.next_key += 1;
                    self.previews.push(PreviewWin { key, msg: id, index: i, name, path: dest.to_string_lossy().into_owned(), web: None, failed: false, tries: 0, last: None });
                }
                Action::OpenAttachment(id, i) | Action::SaveAttachment(id, i) => {
                    let save = matches!(a, Action::SaveAttachment(..));
                    let Some(m) = self.msg(id) else { continue };
                    let name = safe_name(&m.attachments.get(i).cloned().unwrap_or_else(|| t!("misc.chat.attachment").into_owned()));
                    let Some(src) = m.attachment_files.get(i).filter(|f| std::path::Path::new(f).exists()).cloned() else {
                        self.set_status(t!("ui.actions.attachment_missing"));
                        continue;
                    };
                    if save {
                        let home = std::env::var("USERPROFILE").unwrap_or_else(|_| ".".into());
                        let dir = std::path::Path::new(&home).join("Downloads");
                        let _ = std::fs::create_dir_all(&dir);
                        // don't overwrite: "plik.pdf", "plik (1).pdf", …
                        let p = std::path::Path::new(&name);
                        let stem = p.file_stem().and_then(|s| s.to_str()).map(String::from).unwrap_or_else(|| t!("misc.chat.attachment").into_owned());
                        let ext = p.extension().and_then(|s| s.to_str()).map(|e| format!(".{e}")).unwrap_or_default();
                        let mut dest = dir.join(&name);
                        let mut n = 1;
                        while dest.exists() {
                            dest = dir.join(format!("{stem} ({n}){ext}"));
                            n += 1;
                        }
                        match std::fs::copy(&src, &dest) {
                            Ok(_) => {
                                let shown = dest.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
                                self.set_status(t!("ui.actions.saved_in_downloads", name = shown));
                                let _ = std::process::Command::new("explorer.exe")
                                    .arg(format!("/select,{}", dest.display()))
                                    .spawn();
                            }
                            Err(e) => self.set_status(t!("ui.actions.save_failed", e = e)),
                        }
                    } else {
                        // Open a copy with its real name, so the right program opens it.
                        match copy_for_preview(src.as_ref(), name.as_ref()) {
                            Ok(dest) => open_with_windows(&dest),
                            Err(e) => self.set_status(t!("ui.actions.open_failed_e", e = e)),
                        }
                    }
                }
            }
        }
    }

    /// The message after `id` in the list shown (or the one before it, when it is the last).
    pub(super) fn neighbour(&self, id: u64) -> Option<u64> {
        let ids = self.visible_ids();
        let pos = ids.iter().position(|x| *x == id)?;
        ids.get(pos + 1).or_else(|| pos.checked_sub(1).and_then(|p| ids.get(p))).copied()
    }

    /// Shows the message chosen next in the reading pane (the list keeps the keyboard; it stays unread until read).
    pub(super) fn go_to_neighbour(&mut self, next: Option<u64>) {
        // (the lists are made again with the message gone)
        self.touched = true;
        self.refresh_caches();
        self.selected = next;
        if let Some(n) = next {
            self.actions.push(Action::Show(n));
        }
    }

    /// Test (on a copy of a mailbox, offline): shows the messages of an account's inbox one
    /// after another, so the log tells how long each email takes to appear; then closes.
    pub(super) fn nav_test_step(&mut self, ctx: &egui::Context) {
        // test: a new message window opened right away (a test folder, to try typing in it)
        if std::env::var("POCZTA_OPEN_COMPOSE").is_ok() && self.loading.is_none() {
            use std::sync::atomic::{AtomicBool, Ordering};
            static DONE: AtomicBool = AtomicBool::new(false);
            if !DONE.swap(true, Ordering::Relaxed) {
                self.account_open = false;
                // (a test email from a file goes to the inbox first, to answer or forward it)
                if let Ok(path) = std::env::var("POCZTA_EML") {
                    if let Some(mut m) = std::fs::read(&path).ok().and_then(|raw| net::parse(&raw, true, false)) {
                        m.id = self.store.new_id();
                        m.folder = Folder::Inbox;
                        m.date = Local::now().naive_local();
                        self.store.messages.push(m);
                        self.touched = true;
                        self.refresh_caches();
                    }
                }
                let first = self.store.messages.iter().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date).map(|m| m.id);
                match (std::env::var("POCZTA_OPEN_COMPOSE").as_deref(), first) {
                    (Ok("reply"), Some(id)) => self.actions.push(Action::Reply(id, false)),
                    (Ok("forward"), Some(id)) => self.actions.push(Action::Forward(id)),
                    _ => self.actions.push(Action::NewMessage),
                }
            }
        }
        let Ok(acct) = std::env::var("POCZTA_NAV_TEST") else { return };
        if self.loading.is_some() || self.store.messages.is_empty() {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }
        let now = self.clock();
        let (n, last) = self.nav_test.unwrap_or((0, now - 10.0));
        if n == 0 && self.nav_test.is_none() {
            self.view = MailView::Folder(Folder::Inbox);
            self.view_account = acct.parse().unwrap_or(0);
        }
        if now - last >= 3.0 {
            if n >= 10 {
                crate::diag::log("nav test: done");
                self.quit();
                return;
            }
            let ids = self.visible_ids();
            if let Some(id) = ids.get(n).copied() {
                crate::diag::log(format!("nav test: message {} of the list", n + 1));
                self.actions.push(Action::Show(id));
            }
            self.nav_test = Some((n + 1, now));
        }
        ctx.request_repaint_after(std::time::Duration::from_millis(100));
    }
}
