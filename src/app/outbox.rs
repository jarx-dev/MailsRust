use super::*;
use crate::model::Delivery;
use chrono::{TimeZone, Utc};
use std::io::Read;
use std::path::Path;

pub(super) struct Snapshot {
    action: &'static str,
    result: Receiver<Result<Vec<String>, String>>,
}

// Each attachment gets its own directory so even equal basenames keep their wire name.
fn copy_files(root: &Path, files: &[String], sending: bool) -> Result<Vec<String>, String> {
    let mut total = 0u64;
    let mut paths = Vec::new();
    for (i, source) in files.iter().enumerate() {
        let result = (|| -> std::io::Result<_> {
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt;
                const FILE_SHARE_READ: u32 = 1;
                options.share_mode(FILE_SHARE_READ);
            }
            let mut input = options.open(source)?;
            let size = input.metadata()?.len();
            total = total.saturating_add(size);
            if sending && total > 25 * 1024 * 1024 {
                return Err(std::io::Error::other(t!("compose.error.too_big", size = human_size(total)).into_owned()));
            }
            let name = Path::new(source).file_name().ok_or(std::io::ErrorKind::InvalidInput)?;
            let dir = root.join(i.to_string());
            std::fs::create_dir(&dir)?;
            let path = dir.join(name);
            let mut output = std::fs::File::create_new(&path)?;
            if std::io::copy(&mut input.by_ref().take(size.saturating_add(1)), &mut output)? != size {
                return Err(std::io::Error::other(t!("core.outbox.unreadable").into_owned()));
            }
            output.sync_all()?;
            Ok(path.to_string_lossy().into_owned())
        })();
        paths.push(result.map_err(|e| t!("core.net.attachment_unreadable", file = source, e = e).into_owned())?);
    }
    Ok(paths)
}

fn make_snapshot(files: &[String], sending: bool) -> Result<Vec<String>, String> {
    let dir = crate::db::path().with_file_name("outgoing-files");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let unique = getrandom::u64().map_err(|e| e.to_string())?;
    let root = dir.join(format!("poczta-{unique:016x}"));
    std::fs::create_dir(&root).map_err(|e| e.to_string())?;
    let result = copy_files(&root, files, sending);
    if result.is_err() {
        let _ = std::fs::remove_dir_all(root);
    }
    result
}

/// Called once on the loading worker, before any new composer can create a snapshot.
/// Keep every directory referenced by any folder, including Trash and Sent.
pub(super) fn clean_snapshots(dir: &Path, messages: &[Message]) {
    // Preview directories can contain user-created Save As files. Never sweep them.
    remove_unused_snapshots(dir, messages);
}

fn remove_unused_snapshots(dir: &Path, messages: &[Message]) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    // The mailbox may be opened through a different spelling of the same Windows path.
    // Only the generated directory name identifies a snapshot.
    let live: HashSet<_> = messages.iter().flat_map(|m| &m.attachment_files)
        .filter_map(|file| Some(Path::new(file).parent()?.parent()?.file_name()?.to_str()?.to_ascii_lowercase())).collect();
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry.file_type().is_ok_and(|t| t.is_dir()) { continue; }
        let name = entry.file_name();
        let Some(key) = name.to_str().and_then(|n| n.strip_prefix("poczta-")) else { continue };
        if key.len() == 16 && key.bytes().all(|c| c.is_ascii_hexdigit()) && !live.contains(&name.to_string_lossy().to_ascii_lowercase()) {
            let _ = std::fs::remove_dir_all(path);
        }
    }
}

pub(super) fn snapshot(
    pending: &mut Option<Snapshot>, files: &mut Vec<String>, outcome: &mut Option<&'static str>,
    error: &mut Option<String>, ctx: &egui::Context,
) {
    if let Some(job) = pending {
        *outcome = None;
        match job.result.try_recv() {
            Ok(Ok(paths)) => {
                *files = paths;
                *outcome = Some(job.action);
            }
            Ok(Err(e)) => *error = Some(e),
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => *error = Some(t!("core.outbox.unreadable").into_owned()),
        }
        *pending = None;
    } else if !files.is_empty() && matches!(outcome, Some("send" | "draft")) {
        let action = outcome.take().unwrap();
        let (tx, result) = channel();
        *pending = Some(Snapshot { action, result });
        let files = files.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(make_snapshot(&files, action == "send"));
            ctx.request_repaint();
        });
    }
}

fn due(state: Delivery, now: i64) -> bool {
    matches!(state, Delivery::Waiting(at) if at <= now)
}

pub(super) fn delivery_imminent(queue: &std::collections::BTreeMap<u64, Delivery>, now: i64) -> bool {
    queue.values().any(|&state| matches!(state, Delivery::Waiting(at) if at > now && at <= now.saturating_add(10_000)))
}

// Sending waits for both clocks. Round up so an actionable message never shows 0 s.
fn countdown(ms: i64, guard: std::time::Duration) -> Option<(u64, std::time::Duration)> {
    let left = std::time::Duration::from_millis(ms.max(0) as u64).max(guard);
    if left.is_zero() || left > std::time::Duration::from_secs(10) { return None; }
    let seconds = left.as_secs() + u64::from(left.subsec_nanos() != 0);
    Some((seconds, left - std::time::Duration::from_secs(seconds - 1)))
}

fn next_undo(deadlines: &mut HashMap<u64, std::time::Instant>, now: std::time::Instant) -> Option<std::time::Duration> {
    deadlines.retain(|_, deadline| *deadline > now);
    deadlines.values().min().map(|deadline| *deadline - now)
}

fn earliest_waiting(queue: &std::collections::BTreeMap<u64, Delivery>, eligible: impl Fn(u64) -> bool) -> Option<(i64, u64)> {
    queue.iter().filter_map(|(&id, &state)| match state {
        Delivery::Waiting(at) if eligible(id) => Some((at, id)),
        _ => None,
    }).min()
}

impl MailApp {
    pub(super) fn track_save(&mut self, id: u64) {
        self.pending_saves.insert(id);
        self.db_dirty = true;
        self.save_now = true;
        self.ctx.request_repaint();
    }

    pub(super) fn queue_writable(&self) -> bool {
        !self.read_only && !self.queue_save_error && self.db.is_some() && self.loading.is_none() && self.reopening.is_none()
    }

    pub(super) fn delivery_locked(&self, id: u64) -> bool {
        self.store.deliveries.contains_key(&id) && !self.queue_writable()
    }

    pub(super) fn cancel_delivery(&mut self, id: u64) -> bool {
        if !self.queue_writable() { return false; }
        if self.store.deliveries.remove(&id).is_none() { return false; }
        self.store.senders.remove(&id);
        self.undo_after_save.remove(&id);
        self.undo_deadlines.remove(&id);
        self.pending_cancellations.insert(id);
        self.track_save(id);
        true
    }

    pub(super) fn enqueue_mail(&mut self, id: u64, when: Option<NaiveDateTime>) {
        let state = match when {
            None => {
                self.undo_after_save.insert(id);
                // A crash during the first commit must never shorten the undo interval.
                Delivery::Review
            }
            Some(time) => Local.from_local_datetime(&time).single()
                .map_or(Delivery::Failed, |dt| Delivery::Waiting(dt.timestamp_millis())),
        };
        self.queue_delivery(id, state);
    }

    pub(super) fn queue_delivery(&mut self, id: u64, state: Delivery) {
        if let Some(mail) = self.msg(id) {
            let sender = net::submission_id(self.account_ref(mail.account));
            self.store.senders.entry(id).or_insert(sender);
        }
        self.store.deliveries.insert(id, state);
        self.track_save(id);
    }

    fn sender_matches(&self, mail: &Message) -> bool {
        let account = self.account_ref(mail.account);
        mail.account as usize <= self.store.extra.len()
            && mail.from_addr.trim().eq_ignore_ascii_case(account.email.trim())
            && self.store.senders.get(&mail.id) == Some(&net::submission_id(account))
    }

    pub(super) fn check_outbox(&mut self) {
        if !self.undo_deadlines.is_empty() {
            // egui keeps the earliest request per frame. Renew after intervening repaints.
            if let Some(delay) = next_undo(&mut self.undo_deadlines, std::time::Instant::now()) {
                self.ctx.request_repaint_after(delay);
            }
        }
        if self.store.deliveries.is_empty() || self.loading.is_some() || self.read_only
            || self.shot.is_some() || self.db.is_none() || self.quitting || crate::unseen()
            || self.queue_save_error
            || !self.sending.is_empty() || !self.awaiting_commit.is_empty()
            || std::env::var_os("POCZTA_OFFLINE").is_some() { return; }
        let now = Utc::now().timestamp_millis();
        let Some((at, id)) = earliest_waiting(&self.store.deliveries, |id| {
            self.msg(id).is_some_and(|m| m.folder == Folder::Outbox
                && !self.pending_saves.contains(&id)
                && !self.undo_deadlines.contains_key(&id)
                && !(self.account_open && m.account == 0)
                && !matches!(&self.extra_edit, Some((Some(k), _)) if m.account as usize == k + 1)
                && (self.account_ref(m.account).can_connect() || !self.sender_matches(m)))
        }) else { return };
        let state = Delivery::Waiting(at);
        if !due(state, now) {
            self.ctx.request_repaint_after(std::time::Duration::from_millis(at.saturating_sub(now).min(60_000) as u64));
            return;
        }
        if !self.msg(id).is_some_and(|m| self.sender_matches(m)) {
            self.store.deliveries.insert(id, Delivery::Failed);
            self.set_status(t!("core.outbox.failed"));
        } else {
            // Only a successful redb commit may start SMTP.
            self.awaiting_commit.push((id, state));
            self.store.deliveries.insert(id, Delivery::Review);
        }
        // Only delivery metadata changed, so no message table scan is needed.
        self.pending_saves.insert(id);
        self.save_now = true;
        self.ctx.request_repaint();
    }

    pub(super) fn submit_committed(&mut self) {
        if self.quitting { self.awaiting_commit.clear(); return; }
        for (id, _) in std::mem::take(&mut self.awaiting_commit) {
            if self.store.deliveries.get(&id) != Some(&Delivery::Review) { continue; }
            let Some(mail) = self.msg(id).filter(|m| m.folder == Folder::Outbox).cloned() else { continue };
            let account = self.account_for(mail.account);
            if !self.sender_matches(&mail) || !account.can_connect() {
                self.store.deliveries.insert(id, Delivery::Failed);
                self.set_status(t!("core.outbox.failed"));
                self.track_save(id);
                continue;
            }
            let Some(db) = &self.db else { continue };
            if self.sending.insert(id) {
                self.busy += 1;
                net::send(account, mail, db.reader(), self.tx.clone(), self.ctx.clone());
            }
        }
    }

    fn reopen_mailbox(&mut self) {
        let old = self.db.take();
        if let Some(db) = &old { self.recovery_versions = Some(db.recovery); }
        let Some(expected) = self.recovery_versions else { return };
        let (tx, rx) = channel();
        let ctx = self.ctx.clone();
        self.reopening = Some(rx);
        std::thread::spawn(move || {
            drop(old);
            let _ = tx.send(crate::db::Db::reopen(crate::db::path(), expected));
            ctx.request_repaint();
        });
    }

    pub(super) fn poll_reopen(&mut self) {
        let Some(rx) = &self.reopening else { return };
        let result = match rx.try_recv() {
            Err(std::sync::mpsc::TryRecvError::Empty) => return,
            Err(_) => Err("Mailbox recovery interrupted".into()),
            Ok(result) => result,
        };
        self.reopening = None;
        match result {
            Ok(db) => {
                self.recovery_versions = None;
                self.finder.set_reader(db.reader());
                self.db = Some(db);
                self.db_dirty = true;
                self.save_now = true;
                self.queue_save_error = false;
                // Do not consider any timer until the live edits have been persisted.
                self.pending_saves.extend(self.store.deliveries.keys().copied());
            }
            Err(e) => self.set_status(t!("core.app.save_failed", e = e)),
        }
    }

    pub(super) fn outbox_panel(&mut self, ui: &mut Ui) {
        if self.queue_save_error {
            egui::Panel::top("unsaved-mail").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(FLAG, t!("core.outbox.unsaved"));
                    if self.reopening.is_some() {
                        ui.spinner();
                    } else {
                        if ui.button(t!("core.outbox.retry_save")).clicked() { self.reopen_mailbox(); }
                        if ui.button(t!("core.outbox.quit_unsaved")).clicked() { self.finish_quit(); }
                    }
                });
            });
        }
        if self.store.deliveries.is_empty() || self.loading.is_some() || self.read_only || self.queue_save_error { return; }
        let now = Utc::now().timestamp_millis();
        let tick = std::time::Instant::now();
        let mut rows = Vec::new();
        let mut other = None;
        for (&id, &state) in &self.store.deliveries {
            if self.sending.contains(&id) || self.msg(id).is_none_or(|m| m.folder != Folder::Outbox) { continue; }
            if let Delivery::Waiting(at) = state {
                let guard = self.undo_deadlines.get(&id).map_or(std::time::Duration::ZERO, |end| end.saturating_duration_since(tick));
                if let Some((seconds, delay)) = countdown(at.saturating_sub(now), guard) {
                    ui.ctx().request_repaint_after(delay);
                    rows.push((id, state, Some(seconds)));
                    continue;
                }
                if at > now + 10_000 {
                    ui.ctx().request_repaint_after(std::time::Duration::from_millis((at - now - 10_000) as u64));
                }
            }
            let priority = (Some(id) == self.selected, !matches!(state, Delivery::Waiting(_)), id);
            if other.is_none_or(|(best, _)| priority > best) {
                other = Some((priority, state));
            }
        }
        rows.sort_unstable_by_key(|(id, state, _)| match state {
            Delivery::Waiting(at) => (*at, *id),
            _ => (0, *id),
        });
        if let Some(((_, _, id), state)) = other.filter(|((selected, _, _), _)| rows.is_empty() || *selected) {
            rows.push((id, state, None));
        }
        if rows.is_empty() { return; }
        egui::Panel::top("outbox-status").show(ui, |ui| {
            egui::ScrollArea::vertical().max_height(120.0).show(ui, |ui| {
                for (id, state, timer) in rows {
                    self.outbox_row(ui, id, state, now, timer);
                }
            });
        });
    }

    fn outbox_row(&mut self, ui: &mut Ui, id: u64, state: Delivery, now: i64, timer: Option<u64>) {
        let m = self.msg(id).unwrap();
        let can_retry = state == Delivery::Failed && self.sender_matches(m);
        let subject = format!("{} · {}", m.to, m.subject);
        let label = match state {
            Delivery::Waiting(at) => {
                if let Some(seconds) = timer {
                    t!("core.outbox.countdown", seconds = seconds).into_owned()
                } else if at <= now {
                    t!("compose.status.saved_outbox").into_owned()
                } else {
                    let time = chrono::DateTime::from_timestamp_millis(at).map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M:%S").to_string()).unwrap_or_default();
                    t!("core.outbox.at", time = time).into_owned()
                }
            }
            Delivery::Review => t!("core.outbox.review").into_owned(),
            Delivery::Failed => t!("core.outbox.failed").into_owned(),
        };
        ui.push_id(("delivery", id, matches!(state, Delivery::Waiting(_))), |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(label);
                let action = if matches!(state, Delivery::Waiting(_)) { t!("core.outbox.cancel") } else { t!("core.outbox.undo") };
                if ui.button(action).clicked() && self.cancel_delivery(id) {
                    let next = self.neighbour(id);
                    if let Some(m) = self.msg_mut(id) { m.folder = Folder::Drafts; }
                    self.touched = true;
                    if self.selected == Some(id) { self.go_to_neighbour(next); }
                } else if can_retry && ui.button(t!("core.outbox.retry")).clicked() {
                    self.enqueue_mail(id, None);
                }
                ui.add(egui::Label::new(&subject).truncate()).on_hover_text(&subject);
            });
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_tracks_the_later_deadline_and_wakes_on_second_boundaries() {
        use std::time::Duration as D;
        assert_eq!(countdown(10_001, D::ZERO), None);
        assert_eq!(countdown(10_000, D::ZERO), Some((10, D::from_secs(1))));
        assert_eq!(countdown(7_001, D::ZERO), Some((8, D::from_millis(1))));
        assert_eq!(countdown(-100, D::from_millis(250)), Some((1, D::from_millis(250))));
        assert_eq!(countdown(0, D::ZERO), None);
    }

    #[test]
    fn forward_clock_jump_cannot_skip_the_local_undo_window() {
        let queue = std::collections::BTreeMap::from([(1, Delivery::Waiting(10_000)), (2, Delivery::Waiting(55_000))]);
        let start = std::time::Instant::now();
        let mut deadlines = HashMap::from([(1, start + std::time::Duration::from_secs(10))]);
        for (elapsed, expected) in [(1, 2), (10, 1)] {
            let now = start + std::time::Duration::from_secs(elapsed);
            assert_eq!(next_undo(&mut deadlines, now), (elapsed == 1).then(|| std::time::Duration::from_secs(9)));
            let (at, id) = earliest_waiting(&queue, |id| !deadlines.contains_key(&id)).unwrap();
            assert!(due(Delivery::Waiting(at), 60_000));
            assert_eq!(id, expected);
        }
    }

    #[test]
    fn restart_waits_for_the_undo_window_but_not_distant_schedules() {
        let now = 100_000;
        let mut queue = std::collections::BTreeMap::from([(1, Delivery::Waiting(now + 3_600_000))]);
        assert!(!delivery_imminent(&queue, now));
        queue.insert(2, Delivery::Waiting(now + 8_000));
        assert!(delivery_imminent(&queue, now));
        assert!(!delivery_imminent(&queue, now + 8_000));
    }

    #[test]
    fn retries_do_not_starve_another_account() {
        let mut queue = std::collections::BTreeMap::from([
            (1, Delivery::Waiting(0)), (2, Delivery::Waiting(0)), (3, Delivery::Waiting(1)),
        ]);
        for id in 1..=3 {
            assert_eq!(earliest_waiting(&queue, |_| true).unwrap().1, id);
            queue.insert(id, Delivery::Waiting((id as i64 + 1) * 60_000));
        }
        assert_eq!(earliest_waiting(&queue, |id| id != 1), Some((180_000, 2)));
    }

    #[test]
    fn restart_does_not_retry_an_ambiguous_submission() {
        let mut store = Store::empty();
        store.deliveries.insert(1, Delivery::Waiting(500));
        store.deliveries.insert(2, Delivery::Review);
        store.deliveries.insert(3, Delivery::Failed);
        let restored: Store = serde_json::from_slice(&serde_json::to_vec(&store).unwrap()).unwrap();
        assert!(!due(restored.deliveries[&1], 499));
        assert!(due(restored.deliveries[&1], 500));
        assert!(!due(restored.deliveries[&2], i64::MAX));
        assert!(!due(restored.deliveries[&3], i64::MAX));
    }

    #[test]
    fn cleanup_preserves_referenced_copies_and_other_directories() {
        let dir = std::env::temp_dir().join(format!("poczta-clean-{}", getrandom::u64().unwrap()));
        let live = dir.join("poczta-0000000000000001");
        let stale = dir.join("poczta-0000000000000002");
        let other = dir.join("other");
        for path in [&live, &stale, &other] { std::fs::create_dir_all(path).unwrap(); }
        let mut m = Message::blank();
        m.attachment_files.push(live.join("0").join("invoice.pdf").to_string_lossy().to_uppercase());
        remove_unused_snapshots(&dir, &[m]);
        assert!(live.exists() && other.exists() && !stale.exists());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn snapshot_rejects_an_attachment_held_open_for_writing() {
        let root = std::env::temp_dir().join(format!("poczta-sharing-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("invoice.pdf");
        let writer = std::fs::File::create_new(&file).unwrap();
        let files = vec![file.to_string_lossy().into_owned()];
        assert!(copy_files(&root, &files, true).is_err());
        drop(writer);
        assert!(copy_files(&root, &files, true).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn oversized_attachments_do_not_enter_the_send_queue() {
        let root = std::env::temp_dir().join(format!("poczta-limit-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("large.bin");
        std::fs::File::create_new(&file).unwrap().set_len(25 * 1024 * 1024 + 1).unwrap();
        let files = vec![file.to_string_lossy().into_owned()];
        assert!(copy_files(&root, &files, true).is_err());
        assert!(!root.join("0").exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn snapshot_keeps_name_and_bytes_after_source_changes() {
        let root = std::env::temp_dir().join(format!("poczta-copy-{}", getrandom::u64().unwrap()));
        std::fs::create_dir(&root).unwrap();
        let file = root.join("invoice.pdf");
        std::fs::write(&file, b"approved").unwrap();
        let files = vec![file.to_string_lossy().into_owned()];
        let copy = copy_files(&root, &files, true).unwrap();
        std::fs::write(&file, b"changed").unwrap();
        assert_eq!(std::fs::read(&copy[0]).unwrap(), b"approved");
        assert_eq!(Path::new(&copy[0]).file_name(), file.file_name());
        std::fs::remove_file(file).unwrap();
        assert!(copy_files(&root, &files, true).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
