use super::*;

/// The Gmail label that holds favourite messages.
pub(super) const FAVOURITES: &str = "Ulubione";

/// A new folder's name from what was typed: trimmed, not empty, not the favourites' label, not
/// a folder already there (in any letter case or emoji), and a label Gmail gives back as it was sent
/// (none of its own names, no quotes or backslashes, no "/" at either end).
pub(super) fn folder_name(typed: &str, have: &[String]) -> Option<String> {
    let name = typed.trim();
    let low = name.to_lowercase();
    const GMAIL: [&str; 9] = ["inbox", "sent", "drafts", "spam", "trash", "starred", "important", "unread", "chats"];
    let taken = same_label(name, FAVOURITES) || GMAIL.contains(&low.as_str()) || low.starts_with("[gmail]") || have.iter().any(|f| same_label(f, name));
    let odd = name.contains(['"', '\\']) || name.starts_with('/') || name.ends_with('/');
    (!name.is_empty() && !taken && !odd).then(|| name.to_string())
}

/// Small square button with a double chevron: "»" folds the calendar away, "«" brings it back.
pub(super) fn fold_button(ui: &mut Ui, fold: bool) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::splat(26.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() {
        p.rect_filled(r, CornerRadius::same(4), HOVER());
    }
    let col = if resp.hovered() { ACCENT() } else { MUTED() };
    let s = Stroke::new(1.5, col);
    let c = r.center();
    let dir = if fold { 1.0 } else { -1.0 };
    for dx in [-3.0f32, 2.0] {
        let tip = c + Vec2::new(dx + 2.0 * dir, 0.0);
        let back = c + Vec2::new(dx - 2.0 * dir, 0.0);
        p.line_segment([Pos2::new(back.x, c.y - 4.5), tip], s);
        p.line_segment([tip, Pos2::new(back.x, c.y + 4.5)], s);
    }
    resp
}

/// "n8n › Wymaga działania": a tag's full path without emoji.
pub(super) fn pretty_label(name: &str) -> String {
    let parts: Vec<String> = name.split('/').map(strip_emoji).filter(|s| !s.is_empty()).collect();
    if parts.is_empty() { name.to_string() } else { parts.join(" › ") }
}

/// A small drawn arrow for folding: pointing right (folded) or down (open).
pub(super) fn chevron(p: &egui::Painter, c: Pos2, open: bool, col: Color32) {
    let s = 3.6;
    let stroke = Stroke::new(1.5, col);
    let pts = if open {
        vec![c + Vec2::new(-s, -s * 0.5), c + Vec2::new(0.0, s * 0.5), c + Vec2::new(s, -s * 0.5)]
    } else {
        vec![c + Vec2::new(-s * 0.5, -s), c + Vec2::new(s * 0.5, 0.0), c + Vec2::new(-s * 0.5, s)]
    };
    p.add(egui::Shape::line(pts, stroke));
}

/// Order of names as people expect: capital letters and Polish letters do not move a name.
pub(super) fn sort_key(s: &str) -> String {
    s.trim()
        .to_lowercase()
        .chars()
        .map(|c| match c {
            'ą' => "a~".to_string(),
            'ć' => "c~".to_string(),
            'ę' => "e~".to_string(),
            'ł' => "l~".to_string(),
            'ń' => "n~".to_string(),
            'ó' => "o~".to_string(),
            'ś' => "s~".to_string(),
            'ź' => "z~".to_string(),
            'ż' => "z~~".to_string(),
            c => c.to_string(),
        })
        .collect()
}

pub(super) fn draw_folder_icon(p: &egui::Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.3, col);
    let pts = vec![
        c + Vec2::new(-6.5, -4.5),
        c + Vec2::new(-2.5, -4.5),
        c + Vec2::new(-1.0, -3.0),
        c + Vec2::new(6.5, -3.0),
        c + Vec2::new(6.5, 5.0),
        c + Vec2::new(-6.5, 5.0),
    ];
    p.add(egui::Shape::closed_line(pts, s));
}

/// A small outlined tag (label) symbol, drawn with lines so it looks clean at any size.
pub(super) fn draw_tag_icon(p: &egui::Painter, c: Pos2, col: Color32) {
    let s = Stroke::new(1.3, col);
    let pts = vec![
        c + Vec2::new(-6.0, -5.0),
        c + Vec2::new(1.5, -5.0),
        c + Vec2::new(6.5, 0.0),
        c + Vec2::new(1.5, 5.0),
        c + Vec2::new(-6.0, 5.0),
    ];
    p.add(egui::Shape::closed_line(pts, s));
    p.circle_filled(c + Vec2::new(1.5, 0.0), 1.4, col);
}

impl MailApp {
    /// A row of the left bar as a place to drop a message dragged from the list: outlined while
    /// one that `fits` is held over it; the message when it is let go there.
    pub(super) fn dropped_on(&self, row: &egui::Response, fits: impl Fn(&Message) -> bool) -> Option<u64> {
        let held = row.dnd_hover_payload::<DragMsg>()?;
        if !self.msg(held.0).is_some_and(fits) {
            return None;
        }
        row.ctx.layer_painter(row.layer_id).rect_stroke(row.rect, CornerRadius::same(4), Stroke::new(1.5, ACCENT()), egui::StrokeKind::Inside);
        row.dnd_release_payload::<DragMsg>().map(|d| d.0)
    }

    /// Whether a message dropped on folder `f` goes there: only a move the server makes too, of a
    /// message it knows (its number, an account that connects; a message just moved has none
    /// until the next sync), and archiving only on Gmail (elsewhere it deletes from the server).
    pub(super) fn drop_moves(&self, m: &Message, f: Folder) -> bool {
        if !self.can_move_mail(m.id, f) { return false; }
        let a = self.account_ref(m.account);
        // (test pictures: the demo messages are on no server)
        moves_on_server(m.folder, f) && (self.shot.is_some() || (m.uid.is_some() && a.can_connect()))
    }

    /// Whether a tag (a Gmail label: a tag, the favourites, an own folder) given to `m` reaches
    /// the server too. Elsewhere it would stay on this computer only and a later sync could take
    /// it off again: a Gmail account that connects, a message it has a number for, not in the bin.
    pub(super) fn labels_on_server(&self, m: &Message) -> bool {
        let a = self.account_ref(m.account);
        // (test pictures: the demo messages are on no server)
        self.shot.is_some() || (m.uid.is_some() && a.can_connect() && a.imap_host.trim().eq_ignore_ascii_case("imap.gmail.com") && matches!(m.folder, Folder::Inbox | Folder::Sent | Folder::Junk))
    }

    /// Every tag used on any message, sorted.
    pub(super) fn all_tags(&self) -> Vec<String> {
        match &self.counts {
            Some((_, c)) => c.tags.keys().cloned().collect(),
            None => {
                let set: std::collections::BTreeSet<String> = self.store.messages.iter().flat_map(|m| m.labels.iter().cloned()).collect();
                set.into_iter().collect()
            }
        }
    }

    /// One line in the sidebar's tag list. `key` is the full tag name (or "group/" for a
    /// whole group); `level` 1 is indented under its group.
    pub(super) fn tag_row(&mut self, ui: &mut Ui, key: String, shown: String, count: usize, level: usize, dot: bool) {
        let on = self.view == MailView::Label && self.label_filter == key && self.search.is_empty();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
        let p = ui.painter();
        if on {
            p.rect_filled(r, CornerRadius::same(4), SELECTED());
        } else if resp.hovered() {
            p.rect_filled(r, CornerRadius::same(4), HOVER());
        }
        let x = r.left() + 44.0 + 16.0 * level as f32;
        if dot {
            let (_, fg) = tag_colors(&shown);
            p.circle_filled(Pos2::new(x, r.center().y), 4.5, fg);
        } else {
            draw_folder_icon(p, Pos2::new(x, r.center().y), MUTED());
        }
        p.text(Pos2::new(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, count.to_string(), FontId::proportional(12.0), MUTED());
        // the name stops before the number on the right
        let count_w = text_width(ui, &count.to_string(), FontId::proportional(12.0));
        line(p, Pos2::new(x + 16.0, r.center().y - 10.0), &shown, 14.0, TEXT(), r.right() - x - 38.0 - count_w);
        if resp.clicked() {
            self.label_filter = key.clone();
            self.view = MailView::Label;
            self.search.clear();
            self.selected = self.visible_ids().first().copied();
        }
        if !key.ends_with('/') {
            // (the tags shown are those of the account in focus)
            if let Some(mid) = self.dropped_on(&resp, |m| m.account == self.view_account && !m.labels.contains(&key) && self.labels_on_server(m)) {
                self.actions.push(Action::AddTag(mid, key.clone()));
                self.set_status(t!("ui.actions.tagged", tag = shown));
            }
            resp.context_menu(|ui| {
                if ui.button(t!("ui.sidebar.untag", name = shown)).clicked() {
                    let ids: Vec<u64> = self.store.messages.iter().filter(|m| m.labels.contains(&key)).map(|m| m.id).collect();
                    for id in ids {
                        self.actions.push(Action::RemoveTag(id, key.clone()));
                    }
                    ui.close();
                }
            });
        }
    }

    /// Menu for choosing a message's tags: tick existing ones, or type a new one.
    pub(super) fn tag_menu(&mut self, ui: &mut Ui, id: u64) {
        let current = self.msg(id).map(|m| m.labels.clone()).unwrap_or_default();
        for t in self.all_tags() {
            let mut on = current.contains(&t);
            let (bg, fg) = tag_colors(&display_label(&t));
            let checkbox = ui.scope_id().with(("message-label", id, &t, on));
            let resp = ui.scope_builder(egui::UiBuilder::new().scope_id(checkbox), |ui| {
                ui.checkbox(&mut on, RichText::new(pretty_label(&t)).color(fg).background_color(bg))
            }).inner;
            if resp.changed() {
                self.actions.push(if on { Action::AddTag(id, t.clone()) } else { Action::RemoveTag(id, t.clone()) });
            }
        }
        ui.separator();
        let add_tag = ui.scope_id().with(("new-message-label", id));
        ui.scope_builder(egui::UiBuilder::new().scope_id(add_tag), |ui| ui.horizontal(|ui| {
            let r = ui.add(egui::TextEdit::singleline(&mut self.new_tag).hint_text(t!("ui.sidebar.new_tag")).desired_width(140.0));
            let enter = r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
            if (ui.button(t!("ui.sidebar.add")).clicked() || enter) && !self.new_tag.trim().is_empty() {
                self.actions.push(Action::AddTag(id, self.new_tag.trim().to_string()));
                self.new_tag.clear();
                ui.close();
            }
        }));
    }

    pub(super) fn top_bar(&mut self, ui: &mut Ui) {
        // The bar's empty space works as the window's title bar: drag to move, double-click to maximize.
        // It is registered first, so every button drawn on top of it still gets its own clicks.
        let bar = ui.max_rect().expand2(Vec2::new(8.0, 6.0));
        let drag = ui.interact(bar, id("title-bar"), Sense::click_and_drag());
        if drag.double_clicked() {
            let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
        } else if drag.drag_started_by(egui::PointerButton::Primary) {
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::StartDrag);
        }
        ui.horizontal_centered(|ui| {
            ui.spacing_mut().item_spacing.x = 2.0;
            ui.menu_button(RichText::new(ic::MENU).size(16.0), |ui| {
                if ui.button(t!("ui.sidebar.menu.new_message")).clicked() {
                    self.actions.push(Action::NewMessage);
                    ui.close();
                }
                if ui.button(t!("ui.sidebar.menu.new_event")).clicked() {
                    self.editor = Some(EventEditor::new(self.cal_day, None));
                    ui.close();
                }
                ui.separator();
                if ui.button(t!("ui.sidebar.menu.send_receive")).clicked() {
                    self.actions.push(Action::SendReceive);
                    ui.close();
                }
                if ui.button(t!("ui.sidebar.menu.accounts")).clicked() {
                    self.account_open = true;
                    ui.close();
                }
                // Gmail's rules: only the main account signs in to Google
                if ui
                    .add_enabled(crate::google::ready(&self.store.account), egui::Button::new(t!("ui.sidebar.menu.rules")))
                    .on_disabled_hover_text(t!("ui.sidebar.menu.rules_need_google"))
                    .clicked()
                {
                    self.rules_open = true;
                    ui.close();
                }
                ui.checkbox(&mut self.show_side, t!("ui.sidebar.menu.calendar_panel"));
                if !self.prefs.ai_shares.is_empty()
                    && ui
                        .button(t!("ui.sidebar.menu.stop_ai", n = self.prefs.ai_shares.len()))
                        .on_hover_text(t!("ui.sidebar.menu.stop_ai_hint"))
                        .clicked()
                {
                    self.actions.push(Action::StopAiSharing);
                    ui.close();
                }
                let mut dark = self.prefs.dark;
                if ui.checkbox(&mut dark, t!("ui.sidebar.menu.dark_theme")).changed() {
                    self.set_dark(dark);
                }
                // in both languages, so it is found whichever one is on
                ui.menu_button(format!("{}  Language / Język", ic::GLOBE), |ui| {
                    for (code, name) in crate::i18n::LANGS {
                        if ui.radio(self.prefs.lang == code, name).clicked() {
                            self.set_lang(code);
                            ui.close();
                        }
                    }
                });
                if ui.button(t!("ui.sidebar.menu.add_account")).on_hover_text(t!("ui.sidebar.menu.add_account_hint")).clicked() {
                    self.extra_edit = Some((None, crate::model::Account { display_name: String::new(), email: String::new(), imap_port: 993, smtp_port: 465, demo_name: false, ..Default::default() }));
                    ui.close();
                }
                if ui.button(t!("ui.sidebar.menu.ai_settings")).on_hover_text(t!("ui.sidebar.menu.ai_settings_hint")).clicked() {
                    self.ai_open = true;
                    ui.close();
                }
                if ui.button(t!("ui.sidebar.menu.autoresponder")).on_hover_text(t!("ui.sidebar.menu.autoresponder_hint")).clicked() {
                    self.auto_open = true;
                    ui.close();
                }
                if ui.button(t!("ui.sidebar.menu.google")).on_hover_text(t!("ui.sidebar.menu.google_hint")).clicked() {
                    self.gcal_open = true;
                    ui.close();
                }
                if ui
                    .checkbox(&mut self.prefs.notify, t!("ui.sidebar.menu.notify"))
                    .on_hover_text(t!("ui.sidebar.menu.notify_hint"))
                    .changed()
                {
                    self.save_now = true;
                }
                if ui
                    .checkbox(&mut self.prefs.crash_reports, t!("ui.sidebar.menu.crash_reports"))
                    .on_hover_text(t!("ui.sidebar.menu.crash_reports_hint"))
                    .changed()
                {
                    crate::crash_report::set_enabled(self.prefs.crash_reports && !crate::unseen());
                    self.save_now = true;
                }
                let mut autostart = crate::autostart::is_on();
                if ui
                    .checkbox(&mut autostart, t!("ui.sidebar.menu.autostart"))
                    .on_hover_text(t!("ui.sidebar.menu.autostart_hint"))
                    .changed()
                {
                    if let Err(e) = crate::autostart::set(autostart) {
                        self.flash(&t!("ui.sidebar.menu.autostart_error", e = e));
                    }
                }
                if ui.button(t!("ui.sidebar.menu.diagnostics")).clicked() {
                    self.diag_open = true;
                    ui.close();
                }
                if ui.button(t!("ui.sidebar.menu.about")).clicked() {
                    self.about_open = true;
                    ui.close();
                }
                ui.separator();
                if ui.button(t!("ui.sidebar.menu.quit")).on_hover_text(t!("ui.sidebar.menu.quit_hint")).clicked() {
                    self.quit();
                }
                let (version, build) = crate::update::version();
                ui.label(RichText::new(version).size(11.5).color(MUTED()))
                    .on_hover_text(t!("ui.sidebar.menu.version_hint", build = build));
            });
            ui.add_space(6.0);
            let new_label = if self.module == Module::Calendar { t!("ui.sidebar.toolbar.new_event") } else { t!("ui.sidebar.toolbar.new") };
            if primary_button(ui, &new_label) {
                match self.module {
                    Module::Mail => self.actions.push(Action::NewMessage),
                    Module::Calendar => self.editor = Some(EventEditor::new(self.cal_day, None)),
                    Module::Contacts => self.book_new_person(),
                    // a new conversation (choosing people) is made in Google Chat itself
                    Module::Chat => crate::oauth::open_url(crate::chat::WEB_URL),
                }
            }
            ui.add_space(8.0);
            let compact = ui.available_width() < 1060.0;
            let l = |s: String| if compact { String::new() } else { s };
            match self.module {
                Module::Mail => {
                    if tool_button(ui, ic::REFRESH, &l(t!("ui.sidebar.toolbar.refresh").into_owned()), true) {
                        self.actions.push(Action::SendReceive);
                    }
                    // the open message, as with the Delete key (the next one of the list is shown);
                    // kept apart from Refresh, so a slip doesn't delete
                    tool_sep(ui);
                    let delete_target = self.selected.and_then(|id| self.msg(id).map(|m| (id, m.folder)));
                    let delete_enabled = delete_target.is_some_and(|(id, _)| !self.sending.contains(&id) && !self.editing_draft(id));
                    let delete = ui.scope_id().with(("delete", delete_target, delete_enabled));
                    if ui.scope_builder(egui::UiBuilder::new().scope_id(delete), |ui| {
                        tool_button(ui, ic::DELETE, &l(t!("ui.sidebar.toolbar.delete").into_owned()), delete_enabled)
                    }).inner {
                        if let Some(id) = self.selected {
                            self.actions.push(Action::Delete(id));
                        }
                    }
                    // a message of the bin: back into the inbox
                    if let Some(id) = self.selected.filter(|id| self.msg(*id).is_some_and(|m| m.folder == Folder::Trash)) {
                        let enabled = self.can_move_mail(id, Folder::Inbox);
                        let restore = ui.scope_id().with(("restore", id, enabled));
                        if ui.scope_builder(egui::UiBuilder::new().scope_id(restore), |ui| {
                            tool_button(ui, ic::UNDO, &l(t!("ui.sidebar.toolbar.restore_mail").into_owned()), enabled)
                        }).inner {
                            self.actions.push(Action::Move(id, Folder::Inbox));
                        }
                    }
                    // (the rest of what to do with a message sits on the open message itself)
                }
                Module::Contacts => {}
                Module::Chat => {
                    if tool_button(ui, ic::REFRESH, &l(t!("ui.sidebar.toolbar.refresh").into_owned()), self.chat_ready() && !self.chat.demo) {
                        self.chat_refresh();
                    }
                    if tool_button(ui, ic::OPEN, &l("Google Chat".to_string()), true) {
                        crate::oauth::open_url(crate::chat::WEB_URL);
                    }
                }
                Module::Calendar => {
                    if tool_button(ui, "◎", &t!("ui.sidebar.toolbar.today"), true) {
                        self.cal_day = Local::now().date_naive();
                        self.mini_shown = self.cal_day;
                    }
                    if tool_button(ui, ic::PREV, "", true) {
                        self.cal_day = calendar::shift(self.cal_day, self.cal_view, -1);
                        self.mini_shown = self.cal_day;
                    }
                    if tool_button(ui, ic::NEXT, "", true) {
                        self.cal_day = calendar::shift(self.cal_day, self.cal_view, 1);
                        self.mini_shown = self.cal_day;
                    }
                    tool_sep(ui);
                    if tool_button(ui, "▦", &t!("ui.sidebar.toolbar.month"), true) {
                        self.cal_view = CalView::Month;
                    }
                    if tool_button(ui, "▥", &t!("ui.sidebar.toolbar.week"), true) {
                        self.cal_view = CalView::Week;
                    }
                }
            }
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 0.0;
                let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
                if window_button(ui, WinButton::Close).on_hover_text(t!("ui.sidebar.toolbar.close_hint")).clicked() {
                    self.send_to_tray(ui.ctx());
                }
                let max_kind = if maximized { WinButton::Restore } else { WinButton::Maximize };
                if window_button(ui, max_kind)
                    .on_hover_text(if maximized { t!("ui.sidebar.toolbar.restore") } else { t!("ui.sidebar.toolbar.maximize") })
                    .clicked()
                {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Maximized(!maximized));
                }
                if window_button(ui, WinButton::Minimize).on_hover_text(t!("ui.sidebar.toolbar.minimize")).clicked() {
                    ui.ctx().send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                ui.add_space(6.0);
                // the theme switch: a moon in the light theme, a sun in the dark one
                let (icon, tip) = if self.prefs.dark { (ic::SUN, t!("ui.sidebar.menu.light_theme")) } else { (ic::MOON, t!("ui.sidebar.menu.dark_theme")) };
                let (tr, tresp) = ui.allocate_exact_size(Vec2::new(32.0, 30.0), Sense::click());
                if tresp.hovered() {
                    ui.painter().rect_filled(tr, CornerRadius::same(4), HOVER());
                }
                ui.painter().text(tr.center(), Align2::CENTER_CENTER, icon, FontId::proportional(16.0), ICON());
                if tresp.on_hover_text(tip).clicked() {
                    let on = !self.prefs.dark;
                    self.set_dark(on);
                }
                ui.add_space(6.0);
                ui.spacing_mut().item_spacing.x = 6.0;
                if self.module == Module::Mail {
                    let w = ui.available_width().clamp(160.0, 360.0);
                    let was_empty = self.search.trim().is_empty();
                    let hint = if !self.store.extra.is_empty() {
                        let a = self.account_ref(self.view_account);
                        t!("ui.sidebar.toolbar.search_in", name = if a.display_name.trim().is_empty() { a.email.trim() } else { a.display_name.trim() }).into_owned()
                    } else if self.finder.meaning_ready() {
                        t!("ui.sidebar.toolbar.search_meaning").into_owned()
                    } else {
                        t!("ui.sidebar.toolbar.search").into_owned()
                    };
                    // room on the left for the magnifier and on the right for the clearing ×
                    let r = ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text(RichText::new(hint).italics())
                            .desired_width(w)
                            .margin(Margin { left: 32, right: 30, top: 5, bottom: 5 }),
                    );
                    ui.painter().text(Pos2::new(r.rect.left() + 16.0, r.rect.center().y), Align2::CENTER_CENTER, ic::SEARCH, FontId::proportional(14.0), MUTED());
                    let mut cleared = false;
                    if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Escape)) && !self.search.is_empty() {
                        self.search.clear();
                        cleared = true;
                    }
                    if !self.search.is_empty() {
                        let x = Rect::from_center_size(Pos2::new(r.rect.right() - 15.0, r.rect.center().y), Vec2::splat(22.0));
                        let xr = ui.interact(x, id("search-clear"), Sense::click());
                        if xr.hovered() {
                            ui.painter().rect_filled(x, CornerRadius::same(4), HOVER());
                        }
                        ui.painter().text(x.center(), Align2::CENTER_CENTER, ic::CLEAR, FontId::proportional(11.0), MUTED());
                        if xr.on_hover_text(t!("ui.sidebar.toolbar.search_clear")).clicked() {
                            self.search.clear();
                            cleared = true;
                        }
                    }
                    if r.changed() || cleared {
                        if was_empty {
                            // a new search starts where the person is: in sent mail, received, or everywhere
                            self.scope = match self.view {
                                MailView::Folder(Folder::Sent) => Scope::Sent,
                                MailView::Folder(Folder::Inbox) => Scope::Received,
                                _ => Scope::All,
                            };
                        }
                        let ids = self.visible_ids();
                        if !self.selected.map(|s| ids.contains(&s)).unwrap_or(false) {
                            self.selected = ids.first().copied();
                        }
                    }
                }
            });
        });
    }

    // ------------------------------------------------------------ left side bar

    pub(super) fn nav_bar(&mut self, ui: &mut Ui) {
        egui::Panel::bottom("modules")
            .frame(Frame::new().fill(BG()))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.painter().hline(ui.max_rect().x_range(), ui.max_rect().top(), Stroke::new(1.0, BORDER()));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let unread = self.counts().inbox_unread_all;
                    let mut tabs = vec![(Module::Mail, ic::MAIL, t!("ui.sidebar.nav.mail"), unread), (Module::Calendar, ic::CALENDAR, t!("ui.sidebar.nav.calendar"), 0), (Module::Contacts, ic::PERSON, t!("ui.sidebar.nav.contacts"), 0)];
                    if self.chat_visible() {
                        tabs.push((Module::Chat, ic::CHAT, t!("ui.sidebar.nav.chat"), self.chat.unread));
                    }
                    // four tabs fit the narrowest panel too
                    let w = (ui.available_width() / tabs.len() as f32).floor().min(64.0);
                    for (m, icon, tip, unread) in tabs {
                        let tip = if unread > 0 { format!("{tip} — {}", crate::notify::unread_text(unread)) } else { tip.into_owned() };
                        let resp = icon_tab(ui, icon, self.module == m, w);
                        if unread > 0 {
                            count_badge(ui.painter(), resp.rect.center() + Vec2::new(9.0, -9.0), unread);
                        }
                        if resp.on_hover_text(tip).clicked() {
                            self.module = m;
                        }
                    }
                });
            });
        // What is being prepared in the background: the offline copy and search by meaning.
        let mut notes: Vec<String> = Vec::new();
        if self.store.has_real_mail && self.preview.is_none() && self.store.sync.map(|s| !s.complete).unwrap_or(false) {
            let n = self.counts().folder_count.get(&Folder::Inbox).copied().unwrap_or(0);
            notes.push(i18n::plural("ui.sidebar.downloading", n));
        }
        if let Some(s) = self.finder.status() {
            notes.push(s);
        }
        if !notes.is_empty() {
            let failed = matches!(self.finder.meaning, crate::finder::MeaningState::Failed(_));
            egui::Panel::bottom("background-work")
                .frame(Frame::new().fill(BG()).inner_margin(Margin { left: 10, right: 6, top: 6, bottom: 6 }))
                .show_separator_line(false)
                .show(ui, |ui| {
                    // a still sign instead of a spinning one: a spinner redraws the whole window
                    // 60 times a second for as long as it shows; the note updates once a second
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis(1000));
                    for n in &notes {
                        ui.horizontal(|ui| {
                            if !failed {
                                ui.label(RichText::new("⟳").size(12.0).color(MUTED()));
                            }
                            ui.add(egui::Label::new(RichText::new(n).size(11.5).color(MUTED())).wrap());
                        });
                    }
                    if failed && ui.link(RichText::new(t!("ui.sidebar.retry")).size(11.5)).clicked() {
                        self.finder.retry();
                    }
                });
        }
        egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| match self.module {
            Module::Mail => self.folder_list(ui),
            Module::Calendar => self.calendar_side(ui),
            Module::Contacts => self.contacts_side(ui),
            Module::Chat => self.chat_side(ui),
        });
    }

    pub(super) fn folder_list(&mut self, ui: &mut Ui) {
        ui.add_space(10.0);
        let mut opened = false;
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(t!("ui.sidebar.nav.mail")).font(semibold(16.0)).color(TEXT()));
            // a small "+" at the heading's end: a new folder of one's own (no row of its own)
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.add_space(10.0);
                let add = ui.add(egui::Button::new(RichText::new(ic::ADD).size(12.0).color(MUTED())).frame(false)).on_hover_text(t!("ui.sidebar.new_folder"));
                if add.clicked() {
                    // (a name already being typed stays)
                    self.new_folder.get_or_insert_with(String::new);
                    opened = true;
                }
            });
        });
        ui.add_space(6.0);
        // dense rows, as in eM Client: one row every 27 px
        ui.spacing_mut().item_spacing.y = 1.0;
        let counts = self.counts();
        let (unread_all, flagged) = (counts.unread_all, counts.flagged);
        for (v, icon, n) in [(MailView::Unread, ic::MAIL, unread_all), (MailView::Flagged, ic::FLAG, flagged)] {
            let row = folder_row_r(ui, icon, MUTED(), v.title(), n, v == MailView::Unread, self.view == v && self.search.is_empty(), 28.0);
            if v == MailView::Unread && mark_all_menu(&row, n) {
                self.actions.push(Action::MarkAllRead(None, None));
            }
            if row.clicked() {
                self.view = v;
                if v == MailView::Flagged {
                    self.view_account = 0;
                }
                self.search.clear();
                // (a read message open in another folder doesn't come along into "Nieprzeczytane")
                self.selected = None;
                self.selected = self.visible_ids().first().copied();
            }
        }
        // waiting for your reply (last 7 days): counted again only when something changed
        // (`msg_sig`, not `struct_sig`: any change also lets go of messages that passed the 7 days,
        // as the list does)
        let state = self.msg_sig ^ self.answered.0.rotate_left(17) ^ Local::now().date_naive().num_days_from_ce() as u64 ^ (self.prefs.no_reply_needed.len() as u64).rotate_left(40);
        if self.noreply_count.0 != state {
            let (week_ago, me, login) = self.reply_window();
            let n = self.store.messages.iter().filter(|m| self.waits_for_reply_since(m, week_ago, &me, &login)).count();
            self.noreply_count = (state, n);
        }
        let waiting = self.noreply_count.1;
        if folder_row(ui, ic::REPLY, MUTED(), MailView::NoReply.title(), waiting, self.view == MailView::NoReply && self.search.is_empty(), 28.0) {
            self.view = MailView::NoReply;
            self.view_account = 0;
            self.search.clear();
            self.selected = self.visible_ids().first().copied();
        }
        let favs = counts.tags.get(FAVOURITES).copied().unwrap_or(0);
        let on = self.view == MailView::Label && self.label_filter == FAVOURITES && self.search.is_empty();
        let fav_row = folder_row_r(ui, ic::STAR, Color32::from_rgb(0xE0, 0xA1, 0x00), &t!("ui.sidebar.favourites"), favs, false, on, 28.0);
        if let Some(mid) = self.dropped_on(&fav_row, |m| !m.labels.iter().any(|l| l == FAVOURITES) && self.labels_on_server(m)) {
            self.actions.push(Action::AddTag(mid, FAVOURITES.into()));
            self.set_status(t!("ui.actions.tagged", tag = t!("ui.sidebar.favourites")));
        }
        if fav_row.clicked() {
            self.label_filter = FAVOURITES.to_string();
            self.view = MailView::Label;
            self.search.clear();
            self.selected = self.visible_ids().first().copied();
        }
        // the person's own folders: a Gmail label, with the mail of every account
        for name in self.prefs.my_folders.clone() {
            let n = counts.mine.get(&name).copied().unwrap_or(0);
            let on = self.view == MailView::Mine && self.label_filter == name && self.search.is_empty();
            let row = folder_row_r(ui, ic::FOLDER, MUTED(), &name, n, false, on, 28.0);
            if let Some(mid) = self.dropped_on(&row, |m| !m.labels.iter().any(|l| same_label(l, &name)) && self.labels_on_server(m)) {
                self.actions.push(Action::AddTag(mid, self.folder_label(&name, mid)));
                self.set_status(t!("ui.actions.tagged", tag = name));
            }
            row.context_menu(|ui| {
                if ui.button(t!("ui.sidebar.remove_folder", name = name)).on_hover_text(t!("ui.sidebar.remove_folder_tip")).clicked() {
                    self.prefs.my_folders.retain(|f| *f != name);
                    if self.view == MailView::Mine && self.label_filter == name {
                        self.view = MailView::Folder(Folder::Inbox);
                        self.view_account = 0;
                        self.selected = self.visible_ids().first().copied();
                    }
                    self.save_now = true;
                    ui.close();
                }
            });
            if row.clicked() {
                self.label_filter = name.clone();
                self.view = MailView::Mine;
                self.search.clear();
                self.selected = self.visible_ids().first().copied();
            }
        }
        if let Some(mut text) = self.new_folder.take() {
            // open only while typed into: Enter makes the folder; Escape, a click elsewhere or
            // another module drops it
            let mut keep = false;
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                let r = ui.add(egui::TextEdit::singleline(&mut text).id(id("new-folder")).hint_text(t!("ui.sidebar.new_folder_hint")).desired_width(ui.available_width() - 12.0));
                // (asked for after the field is drawn: on the frame of the click on "+", a focus
                // asked for earlier goes back to nothing, as the click was not on the field)
                if opened {
                    r.request_focus();
                }
                keep = ui.memory(|m| m.has_focus(r.id));
                if r.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                    match folder_name(&text, &self.prefs.my_folders) {
                        Some(name) => {
                            // a Gmail label already there keeps its spelling (Gmail ignores letter case)
                            let low = name.to_lowercase();
                            let name = self.store.messages.iter().flat_map(|m| m.labels.iter()).find(|l| l.to_lowercase() == low).cloned().unwrap_or(name);
                            self.prefs.my_folders.push(name);
                            self.save_now = true;
                        }
                        None if !text.trim().is_empty() => self.set_status(t!("ui.sidebar.folder_name_bad")),
                        None => {}
                    }
                }
            });
            if keep {
                self.new_folder = Some(text);
            }
        }
        ui.add_space(8.0);
        // Account group
        let acc_name = self.store.account.display_name.clone();
        let online = self.can_connect();
        let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());
        if resp.hovered() {
            ui.painter().rect_filled(r, CornerRadius::same(4), HOVER());
        }
        let p = ui.painter();
        chevron(p, Pos2::new(r.left() + 14.0, r.center().y), self.account_expanded, MUTED());
        avatar(p, Pos2::new(r.left() + 36.0, r.center().y), 11.0, &acc_name);
        let w = line(p, Pos2::new(r.left() + 54.0, r.center().y - 9.0), &acc_name, 13.5, TEXT(), r.width() - 80.0);
        p.circle_filled(
            Pos2::new(r.left() + 62.0 + w, r.center().y),
            3.5,
            if online { Color32::from_rgb(0x2E, 0x9E, 0x5B) } else { BORDER() },
        );
        if resp.on_hover_text(if online { t!("ui.sidebar.connected") } else { t!("ui.sidebar.offline") }).clicked() {
            self.account_expanded = !self.account_expanded;
            self.save_now = true;
        }
        let gear = Rect::from_center_size(Pos2::new(r.right() - 16.0, r.center().y), Vec2::splat(24.0));
        let gr = ui.interact(gear, id("acc-gear"), Sense::click());
        ui.painter().text(gear.center(), Align2::CENTER_CENTER, ic::SETTINGS, FontId::proportional(14.0), if gr.hovered() { ACCENT() } else { MUTED() });
        if gr.on_hover_text(t!("ui.sidebar.account_settings")).clicked() {
            self.account_open = true;
        }
        if self.account_expanded {
            for f in Folder::ALL {
                let n = if f == Folder::Drafts || f == Folder::Outbox { &counts.folder_count } else { &counts.folder_unread }.get(&f).copied().unwrap_or(0);
                let col = match f {
                    Folder::Inbox => ACCENT(),
                    Folder::Junk => Color32::from_rgb(0xD9, 0x6B, 0x2B),
                    _ => MUTED(),
                };
                let row = folder_row_r(ui, f.icon(), col, f.name(), n, !matches!(f, Folder::Drafts | Folder::Outbox), self.view == MailView::Folder(f) && self.view_account == 0 && self.search.is_empty(), 44.0);
                let unread = counts.folder_unread.get(&f).copied().unwrap_or(0);
                if mark_all_menu(&row, unread) {
                    self.actions.push(Action::MarkAllRead(Some(0), Some(f)));
                }
                if let Some(mid) = self.dropped_on(&row, |m| m.account == 0 && self.drop_moves(m, f)) {
                    self.actions.push(Action::Move(mid, f));
                }
                if row.clicked() {
                    self.view = MailView::Folder(f);
                    self.view_account = 0;
                    self.search.clear();
                    self.selected = self.visible_ids().first().copied();
                    if let Some(id) = self.selected {
                        // shown, but it stays unread until the person opens it
                        self.actions.push(Action::Show(id));
                    }
                }
            }
        }
        // further accounts: their own folders (their unread mail is also in "Nieprzeczytane")
        for k in 0..self.store.extra.len() {
            let acct = k as u32 + 1;
            let x = self.store.extra[k].account.clone();
            ui.add_space(4.0);
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 30.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(4), HOVER());
            }
            let open = !self.extra_folded.contains(&k);
            let shown = if x.display_name.trim().is_empty() { x.email.clone() } else { x.display_name.clone() };
            let p = ui.painter();
            chevron(p, Pos2::new(r.left() + 14.0, r.center().y), open, MUTED());
            avatar(p, Pos2::new(r.left() + 36.0, r.center().y), 11.0, &shown);
            let w = line(p, Pos2::new(r.left() + 54.0, r.center().y - 9.0), &shown, 13.5, TEXT(), r.width() - 80.0);
            let online = x.can_connect();
            p.circle_filled(Pos2::new(r.left() + 62.0 + w, r.center().y), 3.5, if online { Color32::from_rgb(0x2E, 0x9E, 0x5B) } else { BORDER() });
            if resp.on_hover_text(&x.email).clicked() {
                if open {
                    self.extra_folded.insert(k);
                } else {
                    self.extra_folded.remove(&k);
                }
            }
            let gear = Rect::from_center_size(Pos2::new(r.right() - 16.0, r.center().y), Vec2::splat(24.0));
            let gr = ui.interact(gear, id(("extra-gear", k)), Sense::click());
            ui.painter().text(gear.center(), Align2::CENTER_CENTER, ic::SETTINGS, FontId::proportional(14.0), if gr.hovered() { ACCENT() } else { MUTED() });
            if gr.on_hover_text(t!("ui.sidebar.this_account_settings")).clicked() {
                self.extra_edit = Some((Some(k), x.clone()));
            }
            if open {
                for f in [Folder::Inbox, Folder::Drafts, Folder::Outbox, Folder::Sent, Folder::Junk, Folder::Trash] {
                    let n = if f == Folder::Drafts || f == Folder::Outbox { &counts.acct_count } else { &counts.acct_unread }.get(&(acct, f)).copied().unwrap_or(0);
                    let col = match f {
                        Folder::Inbox => ACCENT(),
                        Folder::Junk => Color32::from_rgb(0xD9, 0x6B, 0x2B),
                        _ => MUTED(),
                    };
                    let on = self.view == MailView::Folder(f) && self.view_account == acct && self.search.is_empty();
                    let row = folder_row_r(ui, f.icon(), col, f.name(), n, !matches!(f, Folder::Drafts | Folder::Outbox), on, 44.0);
                    let unread = counts.acct_unread.get(&(acct, f)).copied().unwrap_or(0);
                    if mark_all_menu(&row, unread) {
                        self.actions.push(Action::MarkAllRead(Some(acct), Some(f)));
                    }
                    if let Some(mid) = self.dropped_on(&row, |m| m.account == acct && self.drop_moves(m, f)) {
                        self.actions.push(Action::Move(mid, f));
                    }
                    if row.clicked() {
                        self.view = MailView::Folder(f);
                        self.view_account = acct;
                        self.search.clear();
                        self.selected = self.visible_ids().first().copied();
                        if let Some(id) = self.selected {
                            self.actions.push(Action::Show(id));
                        }
                    }
                }
            }
        }
        ui.add_space(8.0);
        // Tags (Gmail labels), with how many messages carry each (favourites have their own row).
        let mut tags = counts.tags.clone();
        tags.remove(FAVOURITES);
        // (own folders have their rows up top)
        tags.retain(|t, _| !counts.folder_tags.contains(t));
        if !tags.is_empty() {
            let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
            if resp.hovered() {
                ui.painter().rect_filled(r, CornerRadius::same(4), HOVER());
            }
            let p = ui.painter();
            chevron(p, Pos2::new(r.left() + 14.0, r.center().y), self.tags_open, MUTED());
            draw_tag_icon(p, Pos2::new(r.left() + 33.0, r.center().y), MUTED());
            let tr = p.text(Pos2::new(r.left() + 44.0, r.center().y), Align2::LEFT_CENTER, t!("ui.sidebar.tags"), FontId::proportional(14.0), TEXT());
            if !self.store.extra.is_empty() {
                // several accounts: whose tags these are
                let a = self.account_ref(self.view_account);
                let who = if a.display_name.trim().is_empty() { a.email.trim() } else { a.display_name.trim() };
                let room = r.right() - tr.right() - 16.0;
                line(p, Pos2::new(tr.right() + 6.0, r.center().y - 8.0), &format!("· {}", who), 12.5, MUTED(), room);
            }
            if resp.clicked() {
                self.tags_open = !self.tags_open;
                self.save_now = true;
            }
            if self.tags_open {
                // Nested tags ("n8n/Support") are grouped under their parent ("n8n").
                let mut top: std::collections::BTreeMap<String, (Option<usize>, Vec<(String, usize)>)> = Default::default();
                for (name, n) in tags {
                    match name.split_once('/') {
                        Some((parent, _)) => top.entry(parent.to_string()).or_default().1.push((name, n)),
                        None => top.entry(name.clone()).or_default().0 = Some(n),
                    }
                }
                // groups (folders of tags) first, then single tags; each alphabetically, without
                // minding capital letters or Polish letters
                let mut top: Vec<(String, (Option<usize>, Vec<(String, usize)>))> = top.into_iter().collect();
                top.sort_by_cached_key(|(name, (_, children))| (children.is_empty(), sort_key(&display_label(name))));
                for (_, (_, children)) in top.iter_mut() {
                    children.sort_by_cached_key(|(name, _)| sort_key(&display_label(name)));
                }
                for (parent, (own, children)) in top {
                    if children.is_empty() {
                        self.tag_row(ui, parent.clone(), display_label(&parent), own.unwrap_or(0), 0, true);
                        continue;
                    }
                    // the group's own row shows every message with any tag inside it
                    let total = counts.group_total.get(&parent).copied().unwrap_or(0);
                    let folded = self.prefs.folded_groups.contains(&parent);
                    let row_top = ui.cursor().top();
                    self.tag_row(ui, format!("{parent}/"), display_label(&parent), total, 0, false);
                    // a small arrow in front of the group folds or unfolds its tags
                    let arrow = Rect::from_center_size(Pos2::new(ui.max_rect().left() + 28.0, row_top + 13.0), Vec2::splat(20.0));
                    let ar = ui.interact(arrow, id(("fold-group", parent.as_str())), Sense::click());
                    if ar.hovered() {
                        ui.painter().rect_filled(arrow, CornerRadius::same(4), HOVER());
                    }
                    chevron(ui.painter(), arrow.center(), !folded, if ar.hovered() { ACCENT() } else { MUTED() });
                    if ar.on_hover_text(if folded { t!("ui.sidebar.expand") } else { t!("ui.sidebar.collapse") }).clicked() {
                        if folded {
                            self.prefs.folded_groups.retain(|g| *g != parent);
                        } else {
                            self.prefs.folded_groups.push(parent.clone());
                        }
                        self.save_now = true;
                    }
                    if folded {
                        continue;
                    }
                    for (name, n) in children {
                        let shown = display_label(&name);
                        self.tag_row(ui, name, shown, n, 1, true);
                    }
                }
            }
        }
    }

    pub(super) fn calendar_side(&mut self, ui: &mut Ui) {
        let today = Local::now().date_naive();
        ui.add_space(10.0);
        ui.horizontal(|ui| {
            ui.add_space(12.0);
            ui.label(RichText::new(t!("ui.sidebar.nav.calendar")).font(semibold(16.0)).color(TEXT()));
        });
        ui.add_space(6.0);
        Frame::new().inner_margin(Margin::symmetric(12, 0)).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(i18n::month_year(self.mini_shown)).color(TEXT()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui.add(egui::Button::new(RichText::new(ic::NEXT).size(12.0)).frame(false)).clicked() {
                        self.mini_shown = calendar::shift(self.mini_shown, CalView::Month, 1);
                    }
                    if ui.add(egui::Button::new(RichText::new(ic::PREV).size(12.0)).frame(false)).clicked() {
                        self.mini_shown = calendar::shift(self.mini_shown, CalView::Month, -1);
                    }
                });
            });
            if let Some(d) = calendar::mini_month(ui, "left", &self.store, self.mini_shown, self.cal_day, today) {
                self.cal_day = d;
            }
            ui.add_space(12.0);
            let cats = [t!("ui.sidebar.categories.personal"), t!("ui.sidebar.categories.work"), t!("ui.sidebar.categories.health"), t!("ui.sidebar.categories.meetings")];
            for (i, n) in cats.iter().enumerate() {
                ui.horizontal(|ui| {
                    let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                    ui.painter().rect_stroke(r.shrink(1.0), CornerRadius::same(3), Stroke::new(1.5, EVENT_COLORS[i]), egui::StrokeKind::Inside);
                    ui.label(n.as_ref());
                });
            }
        });
    }

    // ------------------------------------------------------------ right side bar

    pub(super) fn side_bar(&mut self, ui: &mut Ui) {
        let today = Local::now().date_naive();
        egui::Panel::bottom("side-tabs")
            .frame(Frame::new().fill(BG()))
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.painter().hline(ui.max_rect().x_range(), ui.max_rect().top(), Stroke::new(1.0, BORDER()));
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 0.0;
                    let w = ui.available_width() / 3.0;
                    if icon_tab(ui, ic::CALENDAR, self.side_mode == SideMode::Day, w).on_hover_text(t!("ui.sidebar.day")).clicked() {
                        self.side_mode = SideMode::Day;
                    }
                    if icon_tab(ui, ic::LIST, self.side_mode == SideMode::Agenda, w).on_hover_text(t!("ui.sidebar.upcoming")).clicked() {
                        self.side_mode = SideMode::Agenda;
                    }
                    if icon_tab(ui, ic::HISTORY, self.side_mode == SideMode::History, w).on_hover_text(t!("ui.history.tip")).clicked() {
                        self.side_mode = SideMode::History;
                    }
                });
            });
        if self.side_mode == SideMode::History {
            return self.history_side(ui);
        }
        Frame::new().inner_margin(Margin { left: 14, right: 10, top: 10, bottom: 0 }).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(t!("ui.sidebar.nav.calendar")).font(semibold(16.0)).color(TEXT()));
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if fold_button(ui, true).on_hover_text(t!("ui.sidebar.fold_calendar")).clicked() {
                        self.show_side = false;
                        self.save_now = true;
                    }
                });
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 12.0;
                if ui.add(egui::Button::new(RichText::new(ic::PREV).size(13.0)).frame(false)).clicked() {
                    self.side_day -= Duration::days(1);
                }
                if ui.add(egui::Button::new(RichText::new(ic::NEXT).size(13.0)).frame(false)).clicked() {
                    self.side_day += Duration::days(1);
                }
                ui.add_space(6.0);
                let label = if self.side_mode == SideMode::Day {
                    format!("{}  ⌄", i18n::day_month(self.side_day))
                } else {
                    t!("ui.sidebar.from_date", date = i18n::day_month(self.side_day)).into_owned()
                };
                if ui.add(egui::Button::new(RichText::new(label).font(semibold(13.5))).frame(false)).clicked() {
                    self.side_picker = !self.side_picker;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if ui
                        .add(egui::Button::new(RichText::new("+").size(20.0)).frame(false))
                        .on_hover_text(t!("ui.sidebar.new_event_hint"))
                        .clicked()
                    {
                        self.editor = Some(EventEditor::new(self.side_day, None));
                    }
                });
            });
            if self.side_picker {
                if let Some(d) = calendar::mini_month(ui, "right", &self.store, self.side_day, self.side_day, today) {
                    self.side_day = d;
                    self.side_picker = false;
                }
            }
        });
        match self.side_mode {
            SideMode::History => {}
            SideMode::Day => {
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    ui.add_space(12.0);
                    ui.label(RichText::new(t!("ui.sidebar.all_day_head")).small().color(MUTED()));
                });
                if let Some(a) = calendar::all_day_row(ui, &self.store, self.side_day, 1, 12.0) {
                    self.cal_action(a);
                }
                let r = ui.available_rect_before_wrap();
                ui.painter().hline(r.x_range(), r.top(), Stroke::new(1.0, BORDER()));
                if let Some(a) = calendar::day_timeline(ui, &self.store, self.side_day, today) {
                    self.cal_action(a);
                }
            }
            SideMode::Agenda => {
                egui::ScrollArea::vertical().id_salt("agenda").auto_shrink([false, false]).show(ui, |ui| {
                    Frame::new().inner_margin(Margin::symmetric(12, 4)).show(ui, |ui| {
                        let mut shown = 0;
                        for k in 0..30 {
                            let d = self.side_day + Duration::days(k);
                            let evs: Vec<Event> = calendar::events_on(&self.store, d).into_iter().cloned().collect();
                            if evs.is_empty() {
                                continue;
                            }
                            let label = if d == today {
                                t!("ui.sidebar.today").into_owned()
                            } else if d == today + Duration::days(1) {
                                t!("ui.sidebar.tomorrow").into_owned()
                            } else {
                                format!("{}, {}", i18n::wd_full(d), i18n::day_month(d))
                            };
                            ui.add_space(6.0);
                            ui.label(RichText::new(label).small().color(MUTED()));
                            for e in evs {
                                let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 24.0), Sense::click());
                                let p = ui.painter();
                                if resp.hovered() {
                                    p.rect_filled(r, CornerRadius::same(4), HOVER());
                                }
                                let c = EVENT_COLORS[e.color % EVENT_COLORS.len()];
                                p.circle_filled(Pos2::new(r.left() + 6.0, r.center().y), 3.5, c);
                                let t = if e.all_day { t!("ui.sidebar.all_day_title", title = e.title).into_owned() } else { format!("{}  {}", e.start.format("%H:%M"), e.title) };
                                line(p, Pos2::new(r.left() + 16.0, r.center().y - 9.0), &t, 13.0, TEXT(), r.width() - 20.0);
                                if resp.clicked() {
                                    self.cal_action(CalAction::Edit(e.id));
                                }
                                shown += 1;
                            }
                        }
                        if shown == 0 {
                            ui.add_space(10.0);
                            ui.label(RichText::new(t!("ui.sidebar.no_events")).color(MUTED()));
                        }
                    });
                });
            }
        }
    }

    pub(super) fn cal_action(&mut self, a: CalAction) {
        match a {
            CalAction::Select(d) => {
                self.cal_day = d;
                self.mini_shown = d;
            }
            CalAction::New(d, t) => {
                self.cal_day = d;
                self.editor = Some(EventEditor::new(d, t));
            }
            CalAction::Edit(id) => {
                if let Some(e) = self.store.events.iter().find(|e| e.id == id) {
                    // a whole-day event in Google: kept as one event a day, all with its id (read
                    // up to 31 days: a longer one is not changed here, or saving would shorten it)
                    let same: Vec<NaiveDate> = if e.all_day && !e.gid.is_empty() { self.store.events.iter().filter(|x| x.gid == e.gid).map(|x| x.date).collect() } else { vec![e.date] };
                    if e.google && (e.gid.is_empty() || same.len() > 31) {
                        let when = if e.all_day { t!("ui.sidebar.all_day").into_owned() } else { format!("{} – {}", e.start.format("%H:%M"), (e.start + Duration::minutes(e.minutes)).format("%H:%M")) };
                        let place = if e.location.is_empty() { String::new() } else { format!(" · {}", e.location) };
                        self.set_status(t!("ui.sidebar.google_event", title = e.title, when = when, place = place));
                    } else {
                        let (first, days) = (same.iter().min().copied().unwrap_or(e.date), same.len() as i64);
                        self.editor = Some(EventEditor::from_event(e, first, days));
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------ mail panes

    pub(super) fn editor_ui(&mut self, ctx: &egui::Context) {
        let google_cal = self.google_calendar();
        let Some(ed) = self.editor.as_mut() else { return };
        // written to Google: a new event (with Google's calendar on), or one that is there
        let gid_of = ed.id.and_then(|id| self.store.events.iter().find(|e| e.id == id)).map(|e| e.gid.clone()).unwrap_or_default();
        let to_google = google_cal && (ed.id.is_none() || !gid_of.is_empty());
        // (test picture: the editor as for Google, without a Google account)
        let to_google = to_google || (self.shot.is_some() && std::env::var("POCZTA_START").as_deref() == Ok("event-editor"));
        match calendar::event_editor(ctx, ed, &self.store, to_google) {
            EditorResult::Keep => {}
            EditorResult::Close => self.editor = None,
            EditorResult::Delete => {
                if let Some(id) = ed.id {
                    // (every day of a whole-day event of Google)
                    self.store.events.retain(|e| e.id != id && (gid_of.is_empty() || e.gid != gid_of));
                    if !gid_of.is_empty() {
                        self.gcal_write(None, gid_of, None);
                    }
                }
                self.editor = None;
                self.set_status(t!("ui.sidebar.event_deleted"));
            }
            EditorResult::Save => {
                let start = if ed.all_day { Some(chrono::NaiveTime::MIN) } else { calendar::parse_time(&ed.start) };
                let Some(start) = start else {
                    ed.error = Some(t!("ui.sidebar.bad_time").into_owned());
                    return;
                };
                if ed.title.trim().is_empty() {
                    ed.error = Some(t!("ui.sidebar.need_title").into_owned());
                    return;
                }
                let guests: Vec<String> = if to_google { ed.guests.split([',', ';']).map(str::trim).filter(|g| !g.is_empty()).map(String::from).collect() } else { vec![] };
                if let Some(bad) = guests.iter().find(|g| g.parse::<lettre::Address>().is_err()) {
                    ed.error = Some(t!("cal.calendar.bad_guest", who = bad).into_owned());
                    return;
                }
                let days = if ed.all_day && to_google { ed.days.clamp(1, 31) } else { 1 };
                let ev = Event {
                    id: 0,
                    title: ed.title.trim().to_string(),
                    date: ed.date,
                    start,
                    minutes: if ed.all_day { 24 * 60 } else { ed.minutes },
                    location: ed.location.clone(),
                    color: ed.color,
                    google: false,
                    all_day: ed.all_day,
                    gid: String::new(),
                };
                let date = ed.date;
                match ed.id {
                    Some(id) => {
                        // (the other days of a whole-day event of Google come back with Google's copy)
                        if !gid_of.is_empty() {
                            self.store.events.retain(|e| e.id == id || e.gid != gid_of);
                        }
                        let mut write: Option<Event> = None;
                        if let Some(e) = self.store.events.iter_mut().find(|e| e.id == id) {
                            *e = Event { id, google: e.google, gid: e.gid.clone(), ..ev };
                            if !gid_of.is_empty() {
                                write = Some(e.clone());
                            }
                        }
                        if let Some(e) = write {
                            self.gcal_write(None, gid_of, Some((e, days, guests)));
                        }
                    }
                    None => {
                        let id = self.store.new_id();
                        let e = Event { id, ..ev };
                        self.store.events.push(e.clone());
                        // with the calendar script, new events go to Google (the copy here is
                        // replaced by Google's own after the next reading)
                        if to_google {
                            self.gcal_write(Some(id), String::new(), Some((e, days, guests)));
                        }
                    }
                }
                self.cal_day = date;
                self.side_day = date;
                self.editor = None;
                self.remind_next = 0.0; // (reminded of at its new time)
                self.set_status(t!("ui.sidebar.event_saved"));
            }
        }
    }
}

/// One folder line: icon, name, count on the right (a plain number, not unread mail).
pub(super) fn folder_row(ui: &mut Ui, icon: &str, icon_col: Color32, name: &str, count: usize, on: bool, indent: f32) -> bool {
    folder_row_r(ui, icon, icon_col, name, count, false, on, indent).clicked()
}

/// A row of the left bar with a right-click menu: "Oznacz wszystkie jako przeczytane" (when
/// something there is unread); true when that was chosen.
pub(super) fn mark_all_menu(resp: &egui::Response, unread: usize) -> bool {
    let mut chosen = false;
    resp.context_menu(|ui| {
        if ui.add_enabled(unread > 0, egui::Button::new(t!("ui.sidebar.mark_all_read"))).clicked() {
            chosen = true;
            ui.close();
        }
    });
    chosen
}

/// `unread`: the count is of unread mail (blue and bold); otherwise a plain grey number.
#[allow(clippy::too_many_arguments)]
pub(super) fn folder_row_r(ui: &mut Ui, icon: &str, icon_col: Color32, name: &str, count: usize, unread: bool, on: bool, indent: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(ui.available_width(), 26.0), Sense::click());
    let p = ui.painter();
    if on {
        p.rect_filled(r, CornerRadius::same(4), SELECTED());
    } else if resp.hovered() {
        p.rect_filled(r, CornerRadius::same(4), HOVER());
    }
    p.text(Pos2::new(r.left() + indent, r.center().y), Align2::CENTER_CENTER, icon, FontId::proportional(15.0), icon_col);
    let count_txt = if count > 0 { count.to_string() } else { String::new() };
    let (count_font, count_col) = if unread { (semibold(12.5), ACCENT()) } else { (FontId::proportional(12.0), MUTED()) };
    p.text(Pos2::new(r.right() - 12.0, r.center().y), Align2::RIGHT_CENTER, &count_txt, count_font, count_col);
    line(p, Pos2::new(r.left() + indent + 16.0, r.center().y - 10.0), name, 14.0, TEXT(), r.width() - indent - 56.0);
    resp
}

/// Icon-only tab with a blue underline when active (bottom module bars).
pub(super) fn icon_tab(ui: &mut Ui, icon: &str, on: bool, w: f32) -> egui::Response {
    let (r, resp) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::click());
    let p = ui.painter();
    if resp.hovered() && !on {
        p.rect_filled(r, CornerRadius::ZERO, HOVER());
    }
    p.text(r.center(), Align2::CENTER_CENTER, icon, FontId::proportional(20.0), if on { ACCENT() } else { MUTED() });
    if on {
        p.hline(r.x_range(), r.bottom() - 1.5, Stroke::new(3.0, ACCENT()));
    }
    resp
}

/// A small red number (unread messages) at `at`.
pub(super) fn count_badge(p: &egui::Painter, at: Pos2, n: usize) {
    let text = crate::notify::label(n);
    let font = FontId::proportional(10.0);
    let galley = p.layout_no_wrap(text, font, Color32::WHITE);
    let w = (galley.size().x + 8.0).max(16.0);
    let r = Rect::from_center_size(at + Vec2::new(w / 2.0 - 8.0, 0.0), Vec2::new(w, 16.0));
    p.rect_filled(r.expand(1.5), CornerRadius::same(10), BG());
    p.rect_filled(r, CornerRadius::same(8), Color32::from_rgb(0xE5, 0x39, 0x35));
    p.galley(r.center() - galley.size() / 2.0, galley, Color32::WHITE);
}
