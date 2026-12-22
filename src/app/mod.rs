use crate::calendar::{self, CalAction, CalView, EditorResult, EventEditor};
use crate::model::{Event, Folder, Message, Store};
use crate::net::{self, NetResult};
use crate::i18n;
use crate::html;
use crate::theme::*;
use chrono::{Datelike, Duration, Local, NaiveDate, NaiveDateTime};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Frame, Key, Layout, Margin, Pos2, Rect,
    RichText, Sense, Stroke, Ui, Vec2,
};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};

mod compose;
use compose::*;

mod reading;
use reading::*;

mod list;
use list::*;

mod sidebar;
use sidebar::*;

mod sync;
mod outbox;
pub use sync::{start_loading, Loading};

mod actions;
use actions::*;

mod contacts_ui;
use contacts_ui::*;

mod history;

mod chat_ui;
use chat_ui::*;

mod settings;

mod autoresponder_ui;

mod window;
use window::*;
#[cfg(windows)]
pub use window::another_copy_shown;

fn id(salt: impl std::hash::Hash + std::fmt::Debug) -> egui::Id {
    #[allow(deprecated)]
    egui::Id::new(salt)
}

/// Layout choices the person made, remembered between runs.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(default)]
struct Prefs {
    nav_width: f32,
    list_width: f32,
    side_width: f32,
    tags_open: bool,
    account_expanded: bool,
    show_side: bool,
    side_agenda: bool,
    side_history: bool,
    cal_week: bool,
    /// Tag groups (e.g. "n8n") folded in the sidebar.
    folded_groups: Vec<String>,
    /// the dark theme
    dark: bool,
    /// Emails shared for AI agents over Tailscale: (link name, message id, shared at, unix seconds).
    ai_shares: Vec<(String, u64, i64)>,
    /// the port the sharing server used last time (links keep working after a restart)
    ai_port: u16,
    /// AI agents may search the mail, read messages and leave drafts (MCP, over Tailscale)
    mcp_on: bool,
    /// the key agents use for it, encrypted
    mcp_key: String,
    /// a sound and a note in the corner when new mail comes
    notify: bool,
    /// Google Calendar's secret iCal addresses (one per line), encrypted
    gcal_saved: String,
    /// the secret key written into the calendar script
    gcal_key: String,
    /// messages marked "Nie wymaga odpowiedzi" (left out of the list without replies)
    no_reply_needed: Vec<u64>,
    /// answers to invitations sent by email (meeting id, answer), newest last
    invite_answers: Vec<(String, String)>,
    /// the newest word about each meeting put into the calendar from an email (meeting id,
    /// change count, written at, organiser), newest last
    invite_versions: Vec<(String, i64, String, String)>,
    /// a note in the corner 10 minutes before each meeting of the calendar
    meeting_reminders: bool,
    /// the calendar and the contacts shared with Google (through the Google sign-in)
    google_calendar: bool,
    google_contacts: bool,
    /// Google Chat in the app (Google Workspace accounts)
    google_chat: bool,
    /// the person's own folders: Gmail labels shown with every account's mail, under "Ulubione"
    my_folders: Vec<String>,
    /// an anonymous report after a crash (see crash_report.rs); settings saved before it existed: on
    crash_reports: bool,
    /// the interface language ("en" or "pl"); settings saved before it existed were Polish
    #[serde(default = "lang_before_choice")]
    lang: String,
}

fn lang_before_choice() -> String {
    "pl".into()
}

impl Default for Prefs {
    fn default() -> Self {
        Self {
            nav_width: 250.0,
            list_width: 320.0,
            side_width: 300.0,
            tags_open: true,
            account_expanded: true,
            show_side: true,
            side_agenda: false,
            side_history: false,
            cal_week: false,
            folded_groups: vec![],
            ai_shares: vec![],
            dark: false,
            ai_port: 0,
            mcp_on: false,
            mcp_key: String::new(),
            notify: true,
            gcal_saved: String::new(),
            gcal_key: String::new(),
            no_reply_needed: vec![],
            invite_answers: vec![],
            invite_versions: vec![],
            meeting_reminders: true,
            google_calendar: true,
            google_contacts: true,
            google_chat: true,
            my_folders: vec![],
            crash_reports: true,
            lang: "en".into(),
        }
    }
}

fn rgb(c: [u8; 3]) -> Color32 {
    Color32::from_rgb(c[0], c[1], c[2])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Module {
    Mail,
    Calendar,
    Contacts,
    Chat,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SideMode {
    Day,
    Agenda,
    /// the mail exchanged with the person of the open message
    History,
}

/// New mail (or a chat message, or a meeting soon) just received, told about in a note in the corner of the screen.
struct NewMail {
    ids: Vec<u64>,
    /// the chat conversation the note is about
    chat: Option<String>,
    /// the day of the meeting the note reminds of (a click shows it in the calendar)
    day: Option<NaiveDate>,
}

/// A small outlined folder symbol for a group of tags.
/// The biggest part of `area` that `menu` does not cover (left, right, above or below it).
fn beside(area: Rect, menu: Rect) -> Rect {
    if !area.intersects(menu) {
        return area;
    }
    let parts = [
        Rect::from_min_max(area.min, Pos2::new(menu.left().min(area.right()), area.bottom())),
        Rect::from_min_max(Pos2::new(menu.right().max(area.left()), area.top()), area.max),
        Rect::from_min_max(area.min, Pos2::new(area.right(), menu.top().min(area.bottom()))),
        Rect::from_min_max(Pos2::new(area.left(), menu.bottom().max(area.top())), area.max),
    ];
    parts
        .into_iter()
        .filter(|p| p.width() > 0.0 && p.height() > 0.0)
        .max_by(|a, b| a.area().partial_cmp(&b.area()).unwrap_or(std::cmp::Ordering::Equal))
        .unwrap_or(Rect::NOTHING)
}

fn human_size(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else if n >= 1024 {
        format!("{} KB", n / 1024)
    } else {
        format!("{n} B")
    }
}

/// A file name that Windows accepts.
fn safe_name(name: &str) -> String {
    let s: String = name
        .chars()
        .map(|c| if matches!(c, '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|') || c.is_control() { '_' } else { c })
        .collect();
    let s = s.trim().trim_end_matches('.').to_string();
    if s.is_empty() { t!("misc.chat.attachment").into_owned() } else { s }
}

fn copy_for_preview(path: &std::path::Path, name: &std::ffi::OsStr) -> std::io::Result<std::path::PathBuf> {
    let token = getrandom::u64().map_err(|e| std::io::Error::other(e.to_string()))?;
    let root = crate::model::cache_dir().join("attachment-preview");
    std::fs::create_dir_all(&root)?;
    let dir = root.join(format!("{token:016x}"));
    std::fs::create_dir(&dir)?;
    let copy = dir.join(name);
    std::fs::copy(path, &copy)?;
    let mut permissions = copy.metadata()?.permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&copy, permissions)?;
    Ok(copy)
}

#[test]
fn same_named_previews_keep_separate_bytes() {
    let preview = |data: &[u8]| {
        let file = crate::model::cache_put_checked(data, "pdf").unwrap();
        copy_for_preview(file.as_ref(), "invoice.pdf".as_ref()).unwrap()
    };
    let first = preview(b"first invoice");
    assert!(first.metadata().unwrap().permissions().readonly());
    let second = preview(b"second invoice");
    assert_eq!(std::fs::read(first).unwrap(), b"first invoice");
    assert_eq!(std::fs::read(second).unwrap(), b"second invoice");
}

/// Opens a file or folder with the program Windows uses for it (no shell in between).
fn open_with_windows(path: &std::path::Path) {
    let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
}

/// The calendar read anew: its events, and the calendar-file ids of the meetings Google has.
type CalRead = Result<(Vec<Event>, HashSet<String>), String>;
/// What Google says about an invitation: the meeting's id, what the answer is kept under (see
/// `Invitation::key`), whether an answer was being given, and the answer there (None: no such
/// meeting or guest) or why it could not be had or given.
type InviteNews = (String, String, bool, Result<Option<String>, String>);
/// A connection waiting for new mail: which account, stop, waiting right now, what it tells.
type Watcher = (String, Arc<std::sync::atomic::AtomicBool>, Arc<std::sync::atomic::AtomicBool>, Receiver<net::Watched>);

pub struct MailApp {
    store: Store,
    module: Module,
    view: MailView,
    selected: Option<u64>,
    search: String,
    scope: Scope,
    /// the conversation of the open message: (message, mailbox fingerprint, other messages oldest first)
    thread: std::cell::RefCell<Option<(u64, u64, Arc<Vec<u64>>)>>,
    /// the message whose whole conversation is unfolded
    thread_open: Option<u64>,
    /// earlier messages of the conversation unfolded in place, and whether the open message
    /// itself is folded to one line (both for `thread_for`)
    // Each expansion requests at most one read mark, once its body becomes visible.
    thread_unfolded: std::collections::HashMap<u64, bool>,
    main_folded: bool,
    thread_for: Option<u64>,
    show_side: bool,
    side_mode: SideMode,
    /// the right bar's history: the mail with one person (cached), who, and the search in it
    hist: std::cell::RefCell<Option<Arc<history::History>>>,
    hist_addr: String,
    hist_name: String,
    hist_query: String,
    hist_scope: Scope,
    /// the open message the person was last worked out for, and the last one picked in the history
    hist_for: Option<u64>,
    hist_pick: Option<u64>,
    side_day: NaiveDate,
    side_picker: bool,
    account_expanded: bool,
    composers: Vec<Compose>,
    /// messages opened in windows of their own
    readers: Vec<ReaderWin>,
    /// .eml files read in the background (see `open_files`): the message, or the file's name
    files: (Sender<reading::FileRead>, Receiver<reading::FileRead>),
    /// how many of them are not opened yet
    files_pending: usize,
    /// a file came: the main window is brought back once (minimized again after that, it stays)
    files_show: bool,
    /// attachments shown in windows of their own
    previews: Vec<PreviewWin>,
    /// address suggestions for the recipients boxes, and the mailbox size they were made for
    contacts: Arc<Vec<crate::contacts::Contact>>,
    /// the address book (people and groups, in step with Google Contacts)
    book: crate::book::Book,
    /// shown: None = everyone, Some(MAIL_PEOPLE) = people from the mailbox, else a group
    book_group: Option<String>,
    /// the person being looked at / edited
    book_edit: Option<PersonEdit>,
    book_search: String,
    book_new_group: Option<String>,
    book_rename: Option<String>,
    book_add: String,
    book_rx: Option<Receiver<Result<crate::book::Synced, String>>>,
    book_last: f64,
    book_said: Option<Result<String, String>>,
    contacts_sig: (usize, u64),
    next_key: u64,
    account_open: bool,
    account_edit: Option<crate::model::Account>,
    /// the windows with the AI settings and with the Google Calendar
    ai_open: bool,
    /// the autoresponder window (☰), and its state while open
    auto_open: bool,
    auto_ui: Option<autoresponder_ui::AutoUi>,
    gcal_open: bool,
    /// the window about the program (author, source code)
    about_open: bool,
    /// „Popraw z AI” settings while the account window is open
    ai_set: Option<crate::ai::Settings>,
    /// checking the proxy: (answer or error, models offered)
    ai_check: Option<std::sync::mpsc::Receiver<(Result<String, String>, Vec<String>)>>,
    ai_said: Option<Result<String, String>>,
    ai_models: Vec<String>,
    diag_open: bool,
    diag_testing: std::sync::Arc<std::sync::atomic::AtomicBool>,
    status: String,
    status_at: f64,
    busy: usize,
    tx: Sender<NetResult>,
    rx: Receiver<NetResult>,
    cal_view: CalView,
    cal_day: NaiveDate,
    mini_shown: NaiveDate,
    editor: Option<EventEditor>,
    actions: Vec<Action>,
    shot: Option<PathBuf>,
    frames: u32,
    shot_image: ShotState,
    images: std::collections::HashMap<String, ImgState>,
    img_tx: Sender<(String, Option<Arc<[u8]>>)>,
    img_rx: Receiver<(String, Option<Arc<[u8]>>)>,
    html_cache: Option<(u64, Arc<Vec<html::Block>>)>,
    signing_in: bool,
    /// Gmail's rules of the main account (None: not read yet) and whether they are being read or changed
    rules: Option<Result<crate::google::RuleBook, String>>,
    rules_busy: bool,
    /// the panel of Gmail's rules (menu ☰)
    rules_open: bool,
    /// senders to block once the sign-in allowing the rules comes back
    rules_pending: Vec<String>,
    /// the rule editor (open while Some) and why its last save failed
    rule_edit: Option<crate::google::RuleForm>,
    rule_edit_error: Option<String>,
    save_now: bool,
    mail_view: crate::webview::MailView,
    web_target: Option<(u64, egui::Rect)>,
    /// the open message's conversation: its newer messages (shown folded below it)
    thread_later: Vec<u64>,
    /// when the email view was last clicked, and since when it has had the keyboard without one
    email_clicked: f64,
    kb_stray: Option<f64>,
    /// formatted emails drawn by the app itself (see htmlview.rs): the drawing thread, what was
    /// asked for last (key, message), the picture shown, the link under the pointer
    email_engine: Option<crate::htmlview::Engine>,
    email_asked: (u64, u64),
    email_pic: Option<EmailPic>,
    email_hover: (u64, Option<String>, f64),
    /// the picture of the email shown under an open menu: (message, picture), and whether a
    /// menu was open in the frame before
    mail_shot: Option<(u64, egui::TextureHandle)>,
    menu_open: bool,
    /// what the next message window starts with (sending a message again)
    compose_start: Option<String>,
    /// messages translated into Polish (their translated page), those shown translated now,
    /// translations on their way, and the last problem
    translations: HashMap<u64, String>,
    show_translated: HashSet<u64>,
    translating: HashMap<u64, Receiver<Result<String, String>>>,
    translate_error: Option<(u64, String)>,
    /// phishing checks by AI on their way and done (see `crate::phish`), and the sites of links
    /// that show one address and open another, as each email's page found them
    phish_checking: HashMap<u64, Receiver<crate::phish::Check>>,
    phish_checks: HashMap<u64, crate::phish::Check>,
    links_elsewhere: HashMap<u64, Vec<String>>,
    /// aliases (addy.io and the like) and whether they are the person's own, with the number of
    /// messages when that was worked out (see `my_addresses`)
    own_aliases: HashMap<String, (usize, bool)>,
    list_rect: Option<egui::Rect>,
    label_filter: String,
    tags_open: bool,
    /// changes to make on the servers: (account, change)
    pending_ops: Vec<(u32, net::FolderOp)>,
    /// accounts whose sync has not finished yet
    receiving_left: usize,
    /// the message in the reading pane: (which, since when, already dealt with) — after 3 seconds
    /// on screen it counts as read
    read_timer: Option<(u64, f64, bool)>,
    pub(super) read_painted: Option<u64>,
    /// test: going through messages one after another (how many shown, when the last one was)
    nav_test: Option<(usize, f64)>,
    /// the account whose folders are shown (0: the main one)
    view_account: u32,
    /// the account of the next message window (a reply goes from the account it came to)
    compose_account: u32,
    /// adding or changing a further account: (which, its settings being edited)
    extra_edit: Option<(Option<usize>, crate::model::Account)>,
    /// which further accounts have their folders folded in the left bar
    extra_folded: HashSet<usize>,
    ops_running: bool,
    new_tag: String,
    /// the name being typed for a new folder of the left bar (None: no field shown)
    new_folder: Option<String>,
    receiving: bool,
    quiet_sync: bool,
    last_sync: f64,
    /// The copied people (DW) of older mail were asked for in this session (see `net::fill_copies`).
    copies_asked: bool,
    prefs: Prefs,
    finder: crate::finder::Finder,
    db: Option<crate::db::Db>,
    /// big messages whose full text is being downloaded (by account and server number); true: it failed
    fetching_full: HashMap<(u32, Folder, u32), bool>,
    /// a sync of an inbox finished: its recent big messages are fetched in the background next
    prefetch_due: bool,
    /// of those, the ones waiting in a background batch: opening one fetches it at once instead
    prefetching: std::collections::HashSet<(u32, Folder, u32)>,
    sign_in_error: Option<String>,
    oauth_setup: bool,
    last_scan: f64,
    icon: Arc<egui::IconData>,
    ctx: egui::Context,
    /// a short fingerprint of the mailbox; when it changes, the cached lists are made again
    msg_sig: u64,
    /// the same, but only what conversations depend on (not read / flagged / tags)
    struct_sig: u64,
    /// the messages the autoresponder answered (conversations are grouped again when they change)
    labels_sig: u64,
    /// conversations: subject without "Re:" etc. → message ids; made in the background
    topics: Option<(u64, Arc<HashMap<String, Vec<u64>>>)>,
    topics_rx: Option<Receiver<(u64, HashMap<String, Vec<u64>>, HashMap<u64, NaiveDateTime>, HashMap<u64, u64>)>>,
    /// messages you forwarded: the message -> your forward of it (same conversation)
    forwarded: Arc<HashMap<u64, u64>>,
    /// received messages answered (by a later message of yours to their sender in the same
    /// conversation): when; with a number that changes whenever this is worked out again
    answered: (u64, Arc<HashMap<u64, NaiveDateTime>>),
    /// how many wait for a reply (for the left bar), for the state it was counted in
    noreply_count: (u64, usize),
    /// message id → its place in the mailbox
    index: HashMap<u64, usize>,
    /// the last few lists shown (going back to one, e.g. after a search, is instant)
    vis: std::cell::RefCell<Vec<Arc<VisList>>>,
    counts: Option<(u64, Arc<Counts>)>,
    /// the mailbox being read from disk in the background at startup
    loading: Option<Loading>,
    /// only the newest messages are in `store` yet (the rest still being read); their texts
    preview: Option<crate::db::TextReader>,
    sig_rx: Option<Receiver<crate::signature::Refresh>>,
    sig_seen: Option<(bool, usize)>,
    extra_sig_rx: Option<Receiver<crate::signature::Refresh>>,
    extra_sig_notice: Option<&'static str>,
    sig_google_at: f64,
    sig_notice: Option<&'static str>,
    sig_edit: Option<crate::signature::Editor>,
    extra_sig_edit: Option<crate::signature::Editor>,
    sig_panel: Option<settings::SignaturePanel>,
    extra_sig_panel: Option<settings::SignaturePanel>,
    /// formatted versions of conversation messages unfolded in place, by their file (the file
    /// name follows its content, so a draft saved again gets a new entry)
    card_html: HashMap<String, Arc<Vec<html::Block>>>,
    /// the signature's formatted version, ready to show (for its text)
    sig_blocks: Option<(String, Arc<Vec<html::Block>>)>,
    /// another window of the app has the mailbox open: this one doesn't save anything
    read_only: bool,
    /// emails shared with AI agents over Tailscale
    hub: crate::share::Hub,
    /// why agents can't reach the mailbox (e.g. Tailscale is off), and when that was last tried
    agents_err: Option<String>,
    agents_tried: std::time::Instant,
    /// the icon next to the clock, and what was clicked on it
    _tray: Option<tray_icon::TrayIcon>,
    tray_rx: Receiver<TrayMsg>,
    /// a verified newer build waiting to be swapped in (update.rs), and when the app was last touched
    update_rx: Option<Receiver<PathBuf>>,
    update_staged: Option<PathBuf>,
    last_input: f64,
    /// the taskbar's list of buttons (for the number on the program's button)
    taskbar: Option<crate::notify::Taskbar>,
    taskbar_tried: bool,
    /// the main window (to give it the keyboard back from the email view)
    main_hwnd: Option<isize>,
    /// the number of unread messages shown on the icons, and when it was put there
    badge_shown: Option<usize>,
    badge_at: f64,
    /// the note about new mail in the corner of the screen
    popup: Option<NewMail>,
    /// Google Chat (see chat_ui.rs)
    chat: ChatState,
    /// a short, clearly visible note at the top of the window ("Skopiowano do schowka"): text,
    /// and when it appeared (the app's clock)
    flash: Option<(String, f64)>,
    /// clicks on that note (it lives on a thread of its own)
    popup_click: (Sender<()>, Receiver<()>),
    /// the connection waiting for new mail on the server: (which account, stop, waiting right now, signals)
    watch: Vec<Watcher>,
    /// the server said something changed: fetch as soon as the current work is done
    watch_due: bool,
    /// messages of the outbox handed to the server and not answered yet (never sent twice)
    sending: HashSet<u64>,
    awaiting_commit: Vec<(u64, crate::model::Delivery)>,
    draft_receipts: Vec<(Sender<Result<String, String>>, String)>,
    unreadable_bodies: HashSet<u64>,
    pending_saves: HashSet<u64>,
    undo_after_save: HashSet<u64>,
    undo_deadlines: HashMap<u64, std::time::Instant>,
    pending_cancellations: HashSet<u64>,
    queue_save_error: bool,
    recovery_versions: Option<[u64; 2]>,
    reopening: Option<Receiver<Result<crate::db::Db, String>>>,
    /// Google Calendar: its addresses, the reading on its way, when it was read, what came of it
    gcal_text: String,
    gcal_loaded: bool,
    /// the calendar read anew, and the calendar-file ids of the meetings Google has (none from an iCal address)
    gcal_rx: Option<Receiver<CalRead>>,
    gcal_uids: HashSet<String>,
    gcal_last: f64,
    gcal_said: Option<Result<String, String>>,
    /// "Sprawdź połączenie": the calendar and the contacts, each working or what is missing
    google_check: Option<(Result<String, String>, Result<String, String>)>,
    google_check_rx: Option<Receiver<(Result<String, String>, Result<String, String>)>>,
    /// events written to Google: (event here, made here and to be replaced by Google's copy, answer)
    gcal_push: Option<(Sender<(Option<u64>, Result<(), String>)>, Receiver<(Option<u64>, Result<(), String>)>)>,
    /// invitations read from emails' calendar files (by file; None: not an invitation), the
    /// answers as Google has them or as given here (by the meeting's id: `accepted`,
    /// `tentative`, `declined`, `needsAction`), the meetings already asked Google about in this
    /// run, and what Google says back (the meeting, whether an answer was being given, and the
    /// answer or why it could not be had or given)
    invites: HashMap<String, Option<crate::gcal::Invitation>>,
    invite_said: HashMap<String, String>,
    invite_asked: HashSet<String>,
    invite_rx: Option<(Sender<InviteNews>, Receiver<InviteNews>)>,
    /// meetings already reminded of in this run (title and start: the same meeting from an
    /// invitation and from Google counts once), when to look again, and how many events there
    /// were then (a new one is looked at at once)
    reminded: HashSet<(String, NaiveDateTime)>,
    remind_next: f64,
    remind_events: usize,
    /// ending for good (not just closing the window)
    quitting: bool,
    quit_after_signature: bool,
    /// closed into the tray: the window hidden, off the taskbar (Windows says "not minimized")
    hidden: bool,
    /// started into the tray (`--tray`): the window to be hidden after its first frame
    start_hidden: bool,
    /// put on the taskbar by new mail behind winit's back (`show_minimized`): once opened from
    /// there, winit is told the window is visible, or its next change would hide it again
    shown_by_mail: bool,
    /// the window's place, size and maximized state as eframe last stored them while it was on
    /// screen (see `save_to`)
    last_window: Option<String>,
    /// shown again: the keyboard to come once the window is no longer minimized
    focus_pending: bool,
    /// the password that `password_saved` holds encrypted
    protected_pw: Option<String>,
    /// messages may have changed since the last save
    db_dirty: bool,
    /// something may have changed the messages since they were last looked through
    touched: bool,
    /// a click or key in the last frame (what it did shows in the next one)
    input_last: bool,
    last_check: f64,
    /// when the app was opened, and how many frames were drawn (for the opening time)
    opened: std::time::Instant,
    drawn: u64,
}

impl MailApp {
    /// `preload`: the mailbox, already being read since the program started (see `start_loading`).
    pub fn new(cc: &eframe::CreationContext<'_>, shot: Option<PathBuf>, preload: Option<Loading>) -> Self {
        // search runs in normal use (and in the search test); not while taking the check picture
        let search_on = (shot.is_none() || std::env::var("POCZTA_SEARCH_TEST").is_ok()) && std::env::var("POCZTA_NO_SEARCH").is_err();
        // the language first: the tray menu and every text after it are drawn in it
        let saved = if shot.is_none() { cc.storage.and_then(|s| eframe::get_value::<Prefs>(s, "prefs")) } else { None };
        crate::i18n::set(&saved.as_ref().map(|p| p.lang.clone()).or_else(|| std::env::var("POCZTA_LANG").ok()).unwrap_or_default());
        // a picture or an unseen test run never reports a crash
        crate::crash_report::set_enabled(shot.is_none() && !crate::unseen() && saved.as_ref().is_none_or(|p| p.crash_reports));
        // the real copy offers itself for .eml files, named in the person's language (a test copy's
        // EXE is in a test folder)
        if shot.is_none() && !crate::unseen() && std::env::var_os("POCZTA_DATA_DIR").is_none() {
            std::thread::spawn(crate::open_file::register);
        }
        let t = std::time::Instant::now();
        apply(&cc.egui_ctx);
        crate::diag::took("startup: fonts and colours", t, "");
        // restarted by an update while it was minimized: it stays so (see update.rs)
        if std::env::args().any(|a| a == "--minimized") { cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true)); }
        // The mailbox lives in the local database; the very first time, it is moved there from
        // the older single-file storage.
        let started = std::time::Instant::now();
        // (the speed test of the opening uses a copy of a real mailbox while taking its picture)
        let real = shot.is_none() || std::env::var("POCZTA_SHOT_REAL").is_ok();
        // The mailbox is read from the local database in the background, so the window
        // (with its icon) appears at once and fills in a moment later.
        let db: Option<crate::db::Db> = None;
        let (store, loading) = if real {
            let lrx = preload.unwrap_or_else(start_loading);
            (Store::empty(), Some(lrx))
        } else {
            (Store::sample(), None)
        };
        let (tx, rx) = channel();
        let (img_tx, img_rx) = channel();
        let tray = if shot.is_none() && !crate::unseen() { make_tray(&cc.egui_ctx) } else { (None, channel().1) };
        egui_extras::install_image_loaders(&cc.egui_ctx);
        let today = Local::now().date_naive();
        let mut app = Self {
            store,
            module: Module::Mail,
            view: MailView::Folder(Folder::Inbox),
            selected: None,
            search: String::new(),
            scope: Scope::All,
            thread: Default::default(),
            thread_open: None,
            thread_unfolded: Default::default(),
            main_folded: false,
            thread_for: None,
            show_side: true,
            side_mode: SideMode::Day,
            hist: Default::default(),
            hist_addr: String::new(),
            hist_name: String::new(),
            hist_query: String::new(),
            hist_scope: Scope::All,
            hist_for: None,
            hist_pick: None,
            side_day: today,
            side_picker: false,
            account_expanded: true,
            composers: vec![],
            readers: vec![],
            files: channel(),
            files_pending: 0,
            files_show: false,
            previews: vec![],
            contacts: Default::default(),
            contacts_sig: (0, 0),
            book: crate::book::Book::load(),
            book_group: None,
            book_edit: None,
            book_search: String::new(),
            book_new_group: None,
            book_rename: None,
            book_add: String::new(),
            book_rx: None,
            book_last: -1e9,
            book_said: None,
            next_key: 1,
            account_open: false,
            account_edit: None,
            ai_open: false,
            auto_open: false,
            auto_ui: None,
            about_open: false,
            gcal_open: false,
            ai_set: None,
            ai_check: None,
            ai_said: None,
            ai_models: vec![],
            diag_open: false,
            diag_testing: Default::default(),
            status: String::new(),
            status_at: 0.0,
            busy: 0,
            tx,
            rx,
            cal_view: CalView::Month,
            cal_day: today,
            mini_shown: today,
            editor: None,
            actions: vec![],
            shot,
            frames: 0,
            shot_image: Default::default(),
            images: Default::default(),
            img_tx,
            img_rx,
            html_cache: None,
            signing_in: false,
            rules: None,
            rules_busy: false,
            rules_open: false,
            rules_pending: vec![],
            rule_edit: None,
            rule_edit_error: None,
            save_now: false,
            mail_view: Default::default(),
            web_target: None,
            thread_later: vec![],
            email_clicked: -10.0,
            kb_stray: None,
            email_engine: None,
            email_asked: (0, 0),
            email_pic: None,
            email_hover: (0, None, 0.0),
            mail_shot: None,
            menu_open: false,
            compose_start: None,
            translations: HashMap::new(),
            show_translated: HashSet::new(),
            translating: HashMap::new(),
            translate_error: None,
            phish_checking: HashMap::new(),
            phish_checks: HashMap::new(),
            links_elsewhere: HashMap::new(),
            own_aliases: HashMap::new(),
            list_rect: None,
            label_filter: String::new(),
            tags_open: true,
            pending_ops: vec![],
            receiving_left: 0,
            read_timer: None,
            read_painted: None,
            nav_test: None,
            view_account: 0,
            compose_account: 0,
            extra_edit: None,
            extra_folded: HashSet::new(),
            ops_running: false,
            new_tag: String::new(),
            new_folder: None,
            receiving: false,
            quiet_sync: false,
            last_sync: -1.0,
            copies_asked: false,
            // (the language just set, so the menu shows it also when it came from POCZTA_LANG)
            prefs: Prefs { lang: rust_i18n::locale().to_string(), ..Prefs::default() },
            finder: crate::finder::Finder::new(search_on),
            db,
            fetching_full: Default::default(),
            prefetch_due: false,
            prefetching: Default::default(),
            sign_in_error: None,
            oauth_setup: false,
            last_scan: 0.0,
            icon: crate::icon::icon_data(),
            ctx: cc.egui_ctx.clone(),
            opened: started,
            drawn: 0,
            protected_pw: None,
            _tray: tray.0,
            tray_rx: tray.1,
            update_rx: None,
            update_staged: None,
            last_input: 0.0,
            taskbar: None,
            taskbar_tried: false,
            badge_shown: None,
            main_hwnd: None,
            badge_at: 0.0,
            popup: None,
            chat: ChatState::default(),
            flash: None,
            popup_click: {
                let (tx, rx) = channel();
                // the click wakes the app (it may be minimized)
                (tx, rx)
            },
            watch: Vec::new(),
            watch_due: false,
            sending: HashSet::new(),
            awaiting_commit: vec![],
            draft_receipts: vec![],
            unreadable_bodies: HashSet::new(),
            pending_saves: HashSet::new(),
            undo_after_save: HashSet::new(),
            undo_deadlines: HashMap::new(),
            pending_cancellations: HashSet::new(),
            queue_save_error: false,
            recovery_versions: None,
            reopening: None,
            gcal_text: String::new(),
            gcal_loaded: false,
            gcal_rx: None,
            gcal_uids: HashSet::new(),
            gcal_last: -1e9,
            gcal_said: None,
            google_check: None,
            google_check_rx: None,
            gcal_push: None,
            invites: HashMap::new(),
            invite_said: HashMap::new(),
            invite_asked: HashSet::new(),
            invite_rx: None,
            reminded: HashSet::new(),
            remind_next: 0.0,
            remind_events: 0,
            quitting: false,
            quit_after_signature: false,
            hidden: false,
            start_hidden: false,
            shown_by_mail: false,
            last_window: cc.storage.and_then(|s| s.get_string("window")),
            focus_pending: false,
            db_dirty: true,
            touched: true,
            input_last: false,
            last_check: 0.0,
            msg_sig: 0,
            struct_sig: 0,
            labels_sig: 0,
            topics: None,
            topics_rx: None,
            forwarded: Arc::new(HashMap::new()),
            answered: (0, Arc::new(HashMap::new())),
            noreply_count: (u64::MAX, 0),
            index: HashMap::new(),
            vis: Default::default(),
            counts: None,
            loading,
            preview: None,
            sig_rx: None,
            sig_seen: None,
            extra_sig_rx: None,
            extra_sig_notice: None,
            sig_google_at: -1e9,
            sig_notice: None,
            sig_edit: None,
            extra_sig_edit: None,
            sig_panel: None,
            extra_sig_panel: None,
            card_html: HashMap::new(),
            sig_blocks: None,
            read_only: false,
            hub: crate::share::Hub::new(Some(cc.egui_ctx.clone())),
            agents_err: None,
            agents_tried: std::time::Instant::now(),
        };
        // Panel sizes come from the app's own saved layout, not from the toolkit's older copy.
        cc.egui_ctx.memory_mut(|mem| mem.data.clear());
        // The layout the person left the app in last time.
        if app.shot.is_none() {
            if let Some(p) = saved {
                app.tags_open = p.tags_open;
                app.account_expanded = p.account_expanded;
                app.show_side = p.show_side;
                app.side_mode = if p.side_history {
                    SideMode::History
                } else if p.side_agenda {
                    SideMode::Agenda
                } else {
                    SideMode::Day
                };
                app.cal_view = if p.cal_week { CalView::Week } else { CalView::Month };
                if p.dark {
                    crate::theme::set_dark(true);
                    crate::theme::apply_colors(&cc.egui_ctx);
                }
                app.prefs = p;
                // widths saved while the window was minimized (tiny) are not kept
                if app.prefs.nav_width < 200.0 {
                    app.prefs.nav_width = Prefs::default().nav_width;
                }
                if app.prefs.list_width < 260.0 {
                    app.prefs.list_width = Prefs::default().list_width;
                }
                if app.prefs.side_width < 220.0 {
                    app.prefs.side_width = Prefs::default().side_width;
                }
            }
        }
        // A Google client set up once for this copy of the app makes sign-in a single click.
        if app.store.account.oauth_client_id.trim().is_empty() {
            if let Some((id, secret)) = crate::oauth::builtin_client() {
                app.store.account.oauth_client_id = id;
                app.store.account.oauth_client_secret = secret;
            }
        }
        // started with an email file (double click in Explorer): it opens in a window of its own
        // (a picture never takes the real copy's files)
        if app.shot.is_none() {
            app.open_files();
        }
        // a key pressed inside the email wakes the app
        app.mail_view.wake = Some(cc.egui_ctx.clone());
        let _ = APP_CTX.set(cc.egui_ctx.clone());
        // restarted by an update while it was in the tray: it stays there (hidden in `logic`);
        // with no tray icon, minimized instead
        if std::env::args().any(|a| a == "--tray") {
            if app._tray.is_some() {
                app.hidden = true;
                app.start_hidden = true;
            } else {
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                cc.egui_ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        // test pictures: the AI settings, the Google Calendar window
        app.ai_open = matches!(std::env::var("POCZTA_START").as_deref(), Ok("ai-settings" | "ai-agents" | "ai-error"));
        if std::env::var("POCZTA_START").as_deref() == Ok("ai-error") && app.shot.is_some() {
            app.ai_said = Some(Err(t!("misc.ai.status_error", code = 400, body = "{\"type\":\"error\",\"error\":{\"type\":\"invalid_request_error\",\"message\":\"".to_string() + &"a long answer of the proxy ".repeat(8)).into_owned()));
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("ai-agents") && app.shot.is_some() {
            // (agents' access switched on; a picture never starts the server, see `start_agents`)
            app.prefs.mcp_on = true;
            app.hub.set_key(Some("test".into()));
        }
        app.auto_open = matches!(std::env::var("POCZTA_START").as_deref(), Ok("autoresponder" | "autoresponder-days" | "autoresponder-allday"));
        app.about_open = std::env::var("POCZTA_START").as_deref() == Ok("about");
        app.gcal_open = matches!(std::env::var("POCZTA_START").as_deref(), Ok("account-calendar") | Ok("google-check"));
        app.gcal_open |= std::env::var("POCZTA_START").as_deref() == Ok("google-scopes");
        // (tests: a search typed at the start)
        if let Ok(q) = std::env::var("POCZTA_QUERY") {
            app.search = q;
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("account") {
            app.account_open = true;
            app.store.account.use_gmail();
        }
        // test pictures of Gmail's rules panel and the rule editor (made-up rules, nothing asked of Google)
        let start = std::env::var("POCZTA_START").unwrap_or_default();
        if (start == "rules" || start == "rule-editor") && app.shot.is_some() {
            app.rules_open = true;
            let a = &mut app.store.account;
            a.use_gmail();
            a.oauth_refresh_token = "test".into();
            a.oauth_client_id = "test.apps.googleusercontent.com".into();
            a.oauth_scopes = format!("https://mail.google.com/ {}", crate::google::SCOPE_RULES);
            let filters = serde_json::json!([
                { "id": "1", "criteria": { "from": "offers@shop.example" }, "action": { "addLabelIds": ["TRASH"] } },
                { "id": "2", "criteria": { "from": "invoices@example.com", "hasAttachment": true }, "action": { "addLabelIds": ["Label_1"], "removeLabelIds": ["INBOX", "UNREAD"] } }
            ]);
            let bills = if crate::i18n::is_pl() { "Faktury i rachunki" } else { "Bills" }.to_string();
            let named = |_: &str| bills.clone();
            let rules: Vec<_> = filters.as_array().into_iter().flatten().map(|f| crate::google::describe(f, &named)).collect();
            if start == "rule-editor" {
                let mut form = crate::google::RuleForm::from_filter(&rules[1].raw);
                form.apply = true;
                app.rule_edit = Some(form);
            }
            app.rules = Some(Ok(crate::google::RuleBook { rules, labels: vec![("Label_1".into(), bills)], labels_error: None }));
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("diag") {
            app.diag_open = true;
            crate::diag::log("── sync started (incremental)");
            crate::diag::log("connect + sign in: 712 ms — imap.gmail.com");
            crate::diag::log("older mail: 200 of 1200 downloaded (14 messages/s)");
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("rich") | Ok("rich-preview")) {
            // test picture of the writing window, drawn inside the main window
            cc.egui_ctx.set_embed_viewports(true);
            let png = std::fs::read("assets/poczta.png").unwrap_or_default();
            let pic = crate::rich::store_picture(&png, "png");
            let mut body = "## Podsumowanie zmian

Wpisy są **gotowe** i *sprawdzone*:
- SPF dla `naturbay.de`
- nowy klucz DKIM

To jest <span style=\"color:#c62828\">ważne</span> — proszę o <span style=\"font-size:18px\">potwierdzenie</span>.
".to_string();
            let pic2 = crate::rich::store_picture(&png, "png");
            for p in [&pic, &pic2].into_iter().flatten() {
                body.push_str(&format!("
{}
", crate::rich::image_tag(&p.0, p.2)));
            }
            app.open_composer("Anna Kowalska <anna.kowalska@example.com>".into(), String::new(), "Re: Wpisy DNS".into(), body, None, None);
            if let Some(c) = app.composers.last_mut() {
                for (cid, file, _) in [pic, pic2].into_iter().flatten() {
                    c.images.push((cid, file));
                }
                c.preview = std::env::var("POCZTA_START").as_deref() == Ok("rich-preview");
                c.focused = true;
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("account-signature") {
            app.account_open = true;
            app.store.account.use_gmail();
            app.store.account.signature_source = Some(Vec::new());
            app.store.account.signature_text = "Z poważaniem
Aleks Nowicki
specjalista ds. Informatyki
tel.: 600-100-200".into();
            // laid out like a typical Gmail signature: round photo, name, small icons in the text
            app.store.account.signature_html = "<table style=\"width:600px;font-family:Arial,sans-serif;font-size:14px;color:rgb(51,51,51)\"><tbody><tr>\
                <td style=\"width:140px;vertical-align:top;text-align:center\"><div style=\"width:130px;height:130px;overflow:hidden;border-radius:50%;background-color:#315587\"><img src=\"cid:photo\"></div></td>\
                <td style=\"vertical-align:top;border-left:2px solid #315587;padding-left:10px\"><strong style=\"font-size:16px;color:rgb(0,91,170)\">Aleks <span style=\"color:rgb(198,40,40)\">Nowicki</span></strong><br>specjalista ds. Informatyki<br>Wsparcie IT<br><br>\
                <img src=\"cid:mail\" alt=\"email\" style=\"vertical-align: middle;\"> <a href=\"mailto:aleks@example.com\">aleks@example.com</a><br>\
                <img src=\"cid:phone\" alt=\"phone\" style=\"vertical-align: middle;\"> 600-100-200<br><br>\
                <a href=\"https://example.com\"><img src=\"cid:fb\" alt=\"Facebook\"> </a><a href=\"https://example.org\"><img src=\"cid:li\" alt=\"LinkedIn\"></a></td></tr>\
                <tr><td colspan=\"2\" style=\"padding-top:10px;font-size:11px;color:rgb(119,119,119)\">Wiadomość jest przeznaczona tylko dla jej adresata.</td></tr></tbody></table>".into();
            let icon = |n: u32, c: [u8; 4]| {
                let img = image::RgbaImage::from_fn(n, n, |x, y| {
                    let d = ((x as f32 - n as f32 / 2.0).powi(2) + (y as f32 - n as f32 / 2.0).powi(2)).sqrt();
                    if d < n as f32 / 2.0 - 1.0 { image::Rgba(c) } else { image::Rgba([0, 0, 0, 0]) }
                });
                let mut b = Vec::new();
                let _ = img.write_to(&mut std::io::Cursor::new(&mut b), image::ImageFormat::Png);
                crate::model::cache_put(&b, "png")
            };
            let png = crate::model::cache_put(&std::fs::read("assets/poczta.png").unwrap_or_default(), "png");
            app.store.account.signature_images = vec![
                ("photo".into(), png),
                ("mail".into(), icon(20, [30, 30, 30, 255])),
                ("phone".into(), icon(20, [30, 30, 30, 255])),
                ("fb".into(), icon(24, [24, 119, 242, 255])),
                ("li".into(), icon(24, [10, 102, 194, 255])),
            ];
            if std::env::var("POCZTA_SIGNATURE_EDIT").is_ok() {
                app.sig_edit = Some(crate::signature::Editor::new(&app.store.account));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("account-setup") {
            app.account_open = true;
            app.store.account.use_gmail();
            app.oauth_setup = true;
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("extra") | Ok("extra-dialog") | Ok("extra-unread")) || std::env::var("POCZTA_EXTRA").is_ok() {
            // test picture: a second mail account with a few messages of its own
            let (name, mail) = if std::env::var("POCZTA_EXTRA").is_ok() { ("Aleksandra Przykładowa-Kowalewska", "aleksandra.przykladowa-kowalewska@firma-przykladowa.pl") } else { ("Konto firmowe", "biuro@example.com") };
            let mut x = crate::model::Account { display_name: name.into(), email: mail.into(), username: mail.into(), password: "x".into(), ..Default::default() };
            x.use_gmail();
            x.use_oauth = false;
            app.store.extra.push(crate::model::ExtraAccount { account: x.clone(), ..Default::default() });
            let mine: Vec<crate::model::Message> = app.store.messages.iter().filter(|m| m.folder == Folder::Inbox).take(3).cloned().collect();
            for mut m in mine {
                m.id = app.store.new_id();
                m.account = 1;
                m.read = false;
                m.uid = None;
                m.subject = format!("[biuro] {}", m.subject);
                app.store.messages.push(m);
            }
            match std::env::var("POCZTA_START").as_deref() {
                Ok("extra-dialog") => app.extra_edit = Some((Some(0), x)),
                Ok("extra-unread") => app.view = MailView::Unread,
                _ => {
                    app.view = MailView::Folder(Folder::Inbox);
                    app.view_account = 1;
                    app.account_expanded = false;
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("cc-one") {
            // test picture: one person in "Do", one in "DW"
            if let Some(m) = app.store.messages.iter_mut().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date) {
                m.to = "Zbigniew Szczerbik <zbigniew@example.com>".into();
                m.cc = "Tomasz Ławniczak <tomasz@example.com>".into();
            }
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("cc") | Ok("cc-open")) {
            // test picture: a message to two people, copied to seven
            if let Some(m) = app.store.messages.iter_mut().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date) {
                m.to = "Aleks Nowicki <aleks@example.com>, \"Wiśniewska, Marta\" <marta@example.com>".into();
                m.cc = ["Piotr Nowak <piotr@example.com>", "Ewa Lewandowska <ewa@example.com>", "Tomasz Zieliński <tomasz@example.com>", "Ola Kamińska <ola@example.com>", "jan@example.com", "Biuro <biuro@example.com>", "Kasia Wójcik <kasia@example.com>"].join(", ");
                if std::env::var("POCZTA_START").as_deref() == Ok("cc-open") {
                    let id = m.id;
                    cc.egui_ctx.data_mut(|d| d.insert_temp(egui::Id::new(("rcpt-open", id)), true));
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("event-editor") {
            // test picture: a new whole-day event of two days, with guests (POCZTA_EDITOR_TIMED: with an hour)
            let timed = std::env::var("POCZTA_EDITOR_TIMED").is_ok();
            app.editor = Some(EventEditor { title: "Warsztaty wdrożeniowe".into(), all_day: !timed, days: 2, guests: "anna@example.com, piotr@example.com".into(), ..EventEditor::new(Local::now().date_naive(), None) });
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("remind") {
            // test: a meeting in 5 minutes (the log says it was reminded of, once)
            let at = Local::now().naive_local() + Duration::minutes(5);
            let id = app.store.new_id();
            app.store.events.push(Event { id, title: "Reminder test".into(), date: at.date(), start: at.time(), minutes: 30, location: String::new(), color: 2, google: false, all_day: false, gid: String::new() });
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("invite") {
            // test picture: the open message is an invitation to a meeting today
            let mut ics = crate::gcal::SAMPLE_INVITE.replace("20261120", &Local::now().format("%Y%m%d").to_string());
            if !crate::i18n::is_pl() {
                ics = ics.replace("Przegląd wdrożenia\\, etap 2", "Rollout review\\, phase 2").replace("Sala B", "Room B");
            }
            let file = crate::model::cache_put(ics.as_bytes(), "ics");
            if let Some(m) = app.store.messages.iter_mut().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date) {
                m.attachments.push("invite.ics".into());
                m.attachment_files.push(file);
            }
            // answered "maybe" already, and something else in the calendar during the meeting
            if let Some(inv) = crate::gcal::invitation(crate::gcal::SAMPLE_INVITE) {
                app.invite_said.insert(inv.key(), "tentative".into());
            }
            let start = chrono::Utc::now().date_naive().and_hms_opt(9, 15, 0).unwrap().and_utc().with_timezone(&Local).naive_local();
            let id = app.store.new_id();
            app.store.events.push(Event { id, title: "Stand-up".into(), date: start.date(), start: start.time(), minutes: 15, location: String::new(), color: 1, google: false, all_day: false, gid: String::new() });
        }
        if let Ok(path) = std::env::var("POCZTA_HTML") {
            // test picture: the open message shows this formatted text
            if let Some(m) = app.store.messages.iter_mut().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date) {
                m.html_path = path;
            }
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("delete-unread") | Ok("delete-inbox")) {
            // test picture: the open message deleted; the next one of the list is shown
            if std::env::var("POCZTA_START").as_deref() == Ok("delete-unread") {
                app.view = MailView::Unread;
            }
            app.selected = None;
            app.selected = app.visible_ids().first().copied();
            if let Some(id) = app.selected {
                app.actions.push(Action::Delete(id));
            }
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("trash") | Ok("trash-restore")) {
            // test picture: a message of the bin open (Przywróć on the bar and on the message);
            // with "trash-restore" it is restored at once and the bin shows the next one
            app.view = MailView::Folder(Folder::Trash);
            app.selected = None;
            app.selected = app.visible_ids().first().copied();
            if let Some(id) = app.selected.filter(|_| std::env::var("POCZTA_START").as_deref() == Ok("trash-restore")) {
                app.actions.push(Action::Move(id, Folder::Inbox));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("thread-later") {
            // test picture: a conversation with an earlier message and a newer reply of yours
            if let Some(base) = app.store.messages.iter().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date).cloned() {
                // POCZTA_THREAD_EARLIER=n: n earlier messages (3 or more: some hide behind "Show older")
                let earlier = std::env::var("POCZTA_THREAD_EARLIER").ok().and_then(|n| n.parse::<u8>().ok()).map_or(1, i64::from);
                for k in 0..earlier {
                    let mut before = base.clone();
                    before.id = app.store.new_id();
                    before.date = base.date - Duration::hours(3 * (earlier - k));
                    before.body = "Wcześniejsza wiadomość tej rozmowy.".into();
                    before.html_path = String::new();
                    app.store.messages.push(before);
                }
                let mut after = base.clone();
                after.id = app.store.new_id();
                after.folder = Folder::Sent;
                after.date = base.date + Duration::hours(1);
                after.subject = format!("Re: {}", base.subject);
                after.from_name = app.store.account.display_name.clone();
                after.from_addr = app.store.account.email.clone();
                after.to = format!("{} <{}>", base.from_name, base.from_addr);
                after.body = "Dziękuję, będę w czwartek.".into();
                after.html_path = String::new();
                after.attachments.clear();
                app.store.messages.push(after);
                app.selected = Some(base.id);
                app.thread_for = Some(base.id);
                app.main_folded = std::env::var("POCZTA_FOLD_MAIN").is_ok();
                if std::env::var("POCZTA_THREAD_RETURN").is_ok() {
                    // back from another message after unfolding the whole conversation here
                    app.thread_open = Some(base.id);
                    app.thread_for = None;
                }
            }
        }
        if app.shot.is_some() {
            // test pictures: POCZTA_MY_FOLDERS="A,B" own folders; POCZTA_START=new-folder: a name being typed
            if let Ok(v) = std::env::var("POCZTA_MY_FOLDERS") {
                app.prefs.my_folders = v.split(',').map(|f| f.trim().to_string()).filter(|f| !f.is_empty()).collect();
            }
            if std::env::var("POCZTA_START").as_deref() == Ok("new-folder") {
                app.new_folder = Some("Do zrobienia".into());
                cc.egui_ctx.memory_mut(|m| m.request_focus(id("new-folder")));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("mark-all") {
            // test picture: the inbox marked read as a whole (its number gone)
            app.actions.push(Action::MarkAllRead(Some(0), Some(Folder::Inbox)));
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("unread-kept") {
            // test picture: "Nieprzeczytane" with the open message read meanwhile (it stays listed)
            app.view = MailView::Unread;
            app.selected = None;
            app.selected = app.visible_ids().first().copied();
            if let Some(id) = app.selected {
                if let Some(m) = app.store.messages.iter_mut().find(|m| m.id == id) {
                    m.read = true;
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("many-files") {
            if let Some(m) = app.store.messages.iter_mut().filter(|m| m.folder == Folder::Inbox).max_by_key(|m| m.date) {
                m.attachments = (1..=7).map(|k| format!("Zestawienie operacji na rachunku nr _{k}5987927 za 2026-10 — bardzo długa nazwa pliku.pdf")).collect();
                m.attachment_files = vec![];
            }
        }
        if let Ok(q) = std::env::var("POCZTA_SEARCH") {
            app.search = q;
        }
        if std::env::var("POCZTA_DARK").is_ok() {
            // test picture of the dark theme
            app.prefs.dark = true;
            crate::theme::set_dark(true);
            crate::theme::apply_colors(&cc.egui_ctx);
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("folded") {
            app.show_side = false;
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("history") | Ok("history-tip")) {
            app.side_mode = SideMode::History;
            app.show_side = true;
        }
        if std::env::var("POCZTA_TAG_TEST").is_ok() {
            let sets: [&[&str]; 4] = [
                &["\u{1F680}n8n/\u{1F4BC}Wymaga działania", "Natubay"],
                &["\u{1F680}n8n/\u{1F527} Support", "OTRS"],
                &["\u{1F680}n8n/\u{1F4B0}Faktury i rachunki"],
                &["\u{1F680}n8n/\u{1F4F0} Newsletter", "aptekiprima"],
            ];
            for (m, tags) in app.store.messages.iter_mut().filter(|m| m.folder == Folder::Inbox).zip(sets.iter().cycle()) {
                m.labels = tags.iter().map(|t| t.to_string()).collect();
            }
            if std::env::var("POCZTA_START").as_deref() == Ok("untag") && app.shot.is_some() {
                // test picture: in the "Natubay" tag's list, the open message's tag taken off
                app.view = MailView::Label;
                app.label_filter = "Natubay".into();
                app.selected = app.visible_ids().first().copied();
                if let Some(id) = app.selected {
                    app.actions.push(Action::RemoveTag(id, "Natubay".into()));
                }
            }
        }
        if std::env::var("POCZTA_LOGO_TEST").is_ok() {
            for (who, addr) in [("Zespół rozliczeń", "rozliczenia@wikipedia.org"), ("Dział IT", "it@mozilla.org"), ("Billing team", "billing@wikipedia.org"), ("IT department", "it@mozilla.org")] {
                if let Some(m) = app.store.messages.iter_mut().find(|m| m.from_name == who) {
                    m.from_addr = addr.into();
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("thread") {
            // test picture: an earlier exchange about the same meeting
            if let Some(first) = app.store.messages.iter().find(|m| m.folder == Folder::Inbox).cloned() {
                let me = (app.store.account.display_name.clone(), app.store.account.email.clone());
                let pl = crate::i18n::is_pl();
                let l = |p: &'static str, e: &'static str| if pl { p } else { e };
                let lines = [
                    (true, l("Cześć Anno, czy możemy umówić spotkanie startowe projektu w tym tygodniu?", "Hi Emma, can we set up the project kickoff meeting this week?")),
                    (false, l("Jasne, proponuję czwartek o 10:00. Przygotuję krótki plan.", "Sure, how about Thursday at 10:00? I'll put together a short plan.")),
                    (true, l("Czwartek pasuje. Zaproszę też Piotra i Martę.", "Thursday works. I'll invite Paul and Martha too.")),
                    (false, l("Super, dzięki. Wyślę plan dzień wcześniej.", "Great, thanks. I'll send the plan a day before.")),
                    (true, l("Dodaj proszę punkt o terminach pierwszego przeglądu.", "Please add a point about the first review dates.")),
                ];
                for (i, (mine, text)) in lines.iter().enumerate() {
                    let mut m = first.clone();
                    m.id = app.store.new_id();
                    m.date = first.date - Duration::days(6 - i as i64) - Duration::hours(3);
                    m.subject = if i == 0 { first.subject.clone() } else { format!("RE: {}", first.subject) };
                    m.body = text.to_string();
                    m.html_path.clear();
                    m.attachments.clear();
                    m.labels.clear();
                    m.flagged = false;
                    m.read = true;
                    if i == 4 {
                        // a formatted one, to see it unfolded with its look
                        m.html_path = crate::model::cache_put(
                            l(
                                "<p>Dodaj proszę punkt o <b>terminach pierwszego przeglądu</b>:</p><ul><li>wstępny harmonogram</li><li>kto przygotowuje dane</li></ul><p style=\"color:#1a6\">Dzięki!</p>",
                                "<p>Please add a point about the <b>first review dates</b>:</p><ul><li>a draft schedule</li><li>who prepares the data</li></ul><p style=\"color:#1a6\">Thanks!</p>",
                            ).as_bytes(),
                            "html",
                        );
                        if std::env::var("POCZTA_INVITE_CARD").is_ok() {
                            // test picture: the unfolded card is an invitation, with a link that
                            // shows one site and opens another
                            let ics = crate::gcal::SAMPLE_INVITE.replace("20261120", &Local::now().format("%Y%m%d").to_string());
                            m.attachments.push("invite.ics".into());
                            m.attachment_files.push(crate::model::cache_put(ics.as_bytes(), "ics"));
                            m.html_path = crate::model::cache_put("<p>Logowanie do panelu: <a href=\"https://evil.example/login\">www.mojbank.pl</a> · <a href=\"https://www.mojbank.pl/x\">mojbank.pl</a></p>".as_bytes(), "html");
                        }
                    }
                    if *mine {
                        m.folder = Folder::Sent;
                        m.to = format!("{} <{}>", first.from_name, first.from_addr);
                        m.from_name = me.0.clone();
                        m.from_addr = me.1.clone();
                    }
                    app.store.messages.push(m);
                }
                // the newest earlier one unfolded, as after a click
                if let Some(last) = app.store.messages.last() {
                    app.thread_unfolded.insert(last.id, false);
                    app.thread_for = Some(first.id);
                    app.main_folded = std::env::var("POCZTA_FOLD_MAIN").is_ok();
                }
                if let Some(which) = std::env::var("POCZTA_PARTIAL").ok().filter(|_| app.shot.is_some()) {
                    // test picture: the unfolded one (POCZTA_PARTIAL=main: the open one) stored with its
                    // header only, its text asked for (from a made-up server that refuses at once)
                    let target = if which == "main" { app.store.messages.iter_mut().find(|m| m.id == first.id) } else { app.store.messages.last_mut() };
                    if let Some(m) = target {
                        m.partial = true;
                        m.body.clear();
                        m.html_path.clear();
                        m.uid = Some(1);
                    }
                    let a = &mut app.store.account;
                    (a.imap_host, a.imap_port, a.username, a.password) = ("127.0.0.1".into(), 1, "test".into(), "test".into());
                }
                if std::env::var("POCZTA_OPEN_OLDEST").is_ok() {
                    // test picture: the oldest one open, more newer ones below it than fit
                    let topic = thread_subject(&first.subject);
                    let oldest = app.store.messages.iter().filter(|m| thread_subject(&m.subject) == topic).min_by_key(|m| m.date).map(|m| m.id);
                    app.selected = oldest;
                    app.thread_for = oldest;
                    app.thread_unfolded.clear();
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("syncing") {
            app.busy = 1;
            app.receiving = true;
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("html") {
            app.selected = app.store.messages.iter().find(|m| !m.html_path.is_empty()).map(|m| m.id);
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("contacts") {
            // test picture: the contacts, the first group and its first person
            app.module = Module::Contacts;
            app.book_group = app.book.groups().first().map(|g| g.id.clone());
            if let Some(p) = app.book_group.clone().and_then(|g| app.book.members(&g).first().map(|p| (*p).clone())) {
                app.book_edit = Some(PersonEdit { id: p.id.clone(), name: p.name.clone(), emails: p.emails.join("
"), groups: p.groups.clone(), new: false });
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("calendar") {
            app.module = Module::Calendar;
        }
        // test pictures of the chat: made-up conversations, or the steps that switch it on
        if std::env::var("POCZTA_START").as_deref() == Ok("chat") && app.shot.is_some() {
            app.module = Module::Chat;
            app.chat_demo();
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("chat-setup") && app.shot.is_some() {
            app.module = Module::Chat;
            let a = &mut app.store.account;
            a.use_oauth = true;
            a.oauth_refresh_token = "test".into();
            a.oauth_client_id = "test.apps.googleusercontent.com".into();
            a.google_hd = Some("example.com".into());
            a.oauth_scopes = "https://mail.google.com/ openid email profile".into();
        }
        if app.shot.is_some() && start == "outbox" {
            if let Some(m) = app.store.messages.iter_mut().find(|m| m.folder == Folder::Sent) {
                m.folder = Folder::Outbox;
                app.store.deliveries.insert(m.id, crate::model::Delivery::Waiting(chrono::Utc::now().timestamp_millis() + 10_000));
                app.selected = Some(m.id);
                app.view = MailView::Folder(Folder::Outbox);
                app.touched = true;
            }
        }
        if app.selected.is_none() {
            app.selected = app.visible_ids().first().copied();
        }
        if let Some(id) = app.selected {
            if std::env::var("POCZTA_START").as_deref() == Ok("reply") {
                app.actions.push(Action::Reply(id, false));
            }
            if std::env::var("POCZTA_START").as_deref() == Ok("suggest") {
                app.open_composer("Ewa Kowalska <ewa@example.com>, m".into(), String::new(), String::new(), String::new(), None, None);
            }
        }
        app
    }

    /// Switches between the light and the dark theme (remembered for next time).
    fn set_dark(&mut self, on: bool) {
        self.prefs.dark = on;
        crate::theme::set_dark(on);
        crate::theme::apply_colors(&self.ctx);
        // the email shown, in its new colours
        self.mail_view.retheme();
        self.save_now = true;
        self.ctx.request_repaint();
    }

    /// Switches the interface language at once (remembered for next time).
    fn set_lang(&mut self, lang: &str) {
        if self.prefs.lang == lang {
            return;
        }
        self.prefs.lang = lang.into();
        crate::i18n::set(lang);
        if let Some(t) = &self._tray {
            t.set_menu(Some(Box::new(tray_menu())));
        }
        // the tray tooltip, in the new language
        self.badge_shown = None;
        // AI translations went into the old language: forgotten, and jobs still running are
        // dropped (their results have nowhere to arrive)
        if !self.translations.is_empty() || !self.translating.is_empty() {
            self.translations.clear();
            self.show_translated.clear();
            self.translating.clear();
            self.translate_error = None;
            self.mail_view.reload();
        }
        // (the model's reasons are in the old language too)
        self.phish_checks.clear();
        self.phish_checking.clear();
        self.save_now = true;
        self.ctx.request_repaint();
    }

    fn reader_covered(&self) -> bool {
        self.account_open || self.rules_open || self.extra_edit.is_some() || self.rule_edit.is_some() || self.ai_open || self.auto_open || self.gcal_open || self.about_open || self.diag_open || self.editor.is_some() || self.module != Module::Mail || self.mail_view.in_background()
    }

    /// Ends the app for good (from the tray icon or the menu).
    fn quit(&mut self) {
        if self.queue_save_error || !self.pending_cancellations.is_empty() {
            self.quit_after_signature = false;
            self.show_window(&self.ctx.clone());
            self.set_status(t!("core.outbox.unsaved"));
            return;
        }
        self.finish_quit();
    }

    fn finish_quit(&mut self) {
        if self.composers.iter().any(|c| c.preparing_send_or_save()) {
            self.set_status(t!("compose.safety.copying"));
            return;
        }
        let warning = self.composers.iter().find(|c| c.awaiting_send_confirmation());
        if let Some(c) = warning.or_else(|| self.composers.first()).filter(|_| !crate::unseen()) {
            self.quit_after_signature = false;
            let viewport = egui::ViewportId::from_hash_of(("compose", c.key));
            self.ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Minimized(false));
            self.ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Focus);
            if !c.ask_close && warning.is_none() { self.ctx.send_viewport_cmd_to(viewport, egui::ViewportCommand::Close); }
            return;
        }
        if self.sig_edit.as_ref().is_some_and(|e| e.saving.is_some()) {
            self.quit_after_signature = true;
            self.ctx.request_repaint_after(std::time::Duration::from_secs(1));
            return;
        }
        self.quit_after_signature = false;
        if let Some(draft) = self.account_edit.take() { self.commit_account_edit(draft); }
        self.quitting = true;
        self.ctx.send_viewport_cmd(egui::ViewportCommand::Close);
    }

    /// Seconds since the app started (keeps going while the window is minimized, unlike the
    /// screen's own clock).
    fn clock(&self) -> f64 {
        self.opened.elapsed().as_secs_f64()
    }

    fn set_status(&mut self, s: impl Into<String>) {
        self.status = s.into();
        self.status_at = self.ctx.input(|i| i.time);
    }

    fn msg(&self, id: u64) -> Option<&Message> {
        // (a message opened from a .eml file is only in its reading window)
        if id >= reading::FILE_IDS {
            return self.readers.iter().map(|r| &r.msg).find(|m| m.id == id);
        }
        if let Some(&i) = self.index.get(&id) {
            if let Some(m) = self.store.messages.get(i).filter(|m| m.id == id) {
                return Some(m);
            }
        }
        self.store.messages.iter().find(|m| m.id == id)
    }

    fn msg_mut(&mut self, id: u64) -> Option<&mut Message> {
        if let Some(&i) = self.index.get(&id) {
            if self.store.messages.get(i).is_some_and(|m| m.id == id) {
                return self.store.messages.get_mut(i);
            }
        }
        self.store.messages.iter_mut().find(|m| m.id == id)
    }

    /// Writes the mailbox and account to disk; the password only in its Windows-encrypted form.
    fn save_to(&mut self, mut storage: Option<&mut dyn eframe::Storage>) {
        // eframe has just stored the window as Windows reports it. Minimized or in the tray that
        // is no place, no size and "not maximized", so after a restart (an update comes while the
        // app is in the background) the window came back small, elsewhere and not maximized; the
        // last state from the screen is kept instead
        // shortcut: eframe stores the window every 30 s, so a change in the last 30 s before the
        // window left the screen is not kept; store it on minimize/hide if that turns out to matter
        if let Some(storage) = storage.as_deref_mut() {
            if self.main_hwnd.is_some_and(window_on_screen) {
                self.last_window = storage.get_string("window");
            } else if let Some(w) = &self.last_window {
                storage.set_string("window", w.clone());
            }
        }
        // nothing to save before the mailbox has been read (it would overwrite it with nothing),
        // nor from a second window of the app
        if self.shot.is_some() || self.loading.is_some() || self.read_only || self.queue_save_error {
            return;
        }
        // the password is encrypted again only when it changed (the encrypted form differs every
        // time, which would otherwise make every save look like a change)
        let a = &mut self.store.account;
        if self.protected_pw.as_deref() != Some(a.password.as_str()) {
            a.password_saved = crate::secret::protect(&a.password);
            self.protected_pw = Some(a.password.clone());
        }
        for x in self.store.extra.iter_mut() {
            let a = &mut x.account;
            if crate::secret::unprotect(&a.password_saved).as_deref() != Some(a.password.as_str()) {
                a.password_saved = crate::secret::protect(&a.password);
            }
        }
        // The mailbox goes into the local database, writing only what changed.
        match self.db.as_mut() {
            Some(db) => {
                let t = std::time::Instant::now();
                // the messages are looked through only if something may have changed them
                let dirty = std::mem::take(&mut self.db_dirty) || self.touched;
                // (the message being read keeps its text in memory; the others go back to disk)
                if let Err(e) = db.save(&mut self.store, dirty, self.selected) {
                    eprintln!("database: {e}");
                    crate::diag::log(format!("database error: {e}"));
                    // nothing of it counts as written: the next save looks through the messages
                    // again, and the texts stay in memory
                    self.db_dirty |= dirty;
                    // A failed redb handle cannot confirm another commit. Retry opens a new one.
                    self.set_status(t!("core.app.save_failed", e = e));
                    for (id, previous) in self.awaiting_commit.drain(..) {
                        self.store.deliveries.insert(id, previous);
                    }
                    for (tx, _) in self.draft_receipts.drain(..) {
                        let _ = tx.send(Err("Could not commit draft. Check Drafts before retrying.".into()));
                    }
                    self.queue_save_error = true;
                } else {
                    self.queue_save_error = false;
                    let saved = std::mem::take(&mut self.pending_saves);
                    if !saved.is_empty() { self.ctx.request_repaint(); }
                    // Start the full undo interval after the potentially slow first commit.
                    let undo_until = chrono::Utc::now().timestamp_millis() + 10_000;
                    for id in self.undo_after_save.drain() {
                        if let Some(state) = self.store.deliveries.get_mut(&id) {
                            let delay = std::time::Duration::from_secs(10);
                            self.undo_deadlines.insert(id, std::time::Instant::now() + delay);
                            *state = crate::model::Delivery::Waiting(undo_until);
                            self.pending_saves.insert(id);
                            self.save_now = true;
                            self.ctx.request_repaint();
                        }
                    }
                    if saved.iter().any(|&id| self.msg(id).is_some_and(|m| m.folder == Folder::Drafts)) {
                        self.set_status(t!("compose.status.draft_saved"));
                    }
                    if !self.pending_cancellations.is_empty() {
                        self.pending_cancellations.clear();
                        self.set_status(t!("core.outbox.cancelled"));
                    }
                    for (tx, said) in self.draft_receipts.drain(..) {
                        let _ = tx.send(Ok(said));
                    }
                    if let Some(storage) = storage.as_deref_mut() {
                        eframe::set_value(storage, "store", &"moved to mail.redb");
                    }
                    self.submit_committed();
                }
                crate::diag::took("app: save to database", t, format!("{} messages", self.store.messages.len()));
            }
            None => if let Some(storage) = storage.as_deref_mut() {
                eframe::set_value(storage, "store", &self.store);
            },
        }
        // layout choices
        let p = &mut self.prefs;
        p.tags_open = self.tags_open;
        p.account_expanded = self.account_expanded;
        p.show_side = self.show_side;
        p.side_agenda = self.side_mode == SideMode::Agenda;
        p.side_history = self.side_mode == SideMode::History;
        p.cal_week = self.cal_view == CalView::Week;
        if let Some(storage) = storage {
            eframe::set_value(storage, "prefs", &self.prefs);
        }
        self.finder.save(&self.store.messages);
        crate::diag::give_back_memory();
    }

}

impl eframe::App for MailApp {
    fn raw_input_hook(&mut self, _ctx: &egui::Context, raw: &mut egui::RawInput) {
        // test pictures: a mouse resting over the window must not leave a hover on them
        if self.shot.is_some() {
            raw.events.retain(|e| !matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_) | egui::Event::PointerButton { .. }));
            // POCZTA_DRAG="x1,y1:x2,y2": the picture's own mouse drags from one point to the other
            // (in the window's points), and with POCZTA_DRAG_DROP lets go there; the same point
            // twice is a plain click (never with POCZTA_SHOT_REAL: that mailbox may reach a server)
            let script = if std::env::var("POCZTA_SHOT_REAL").is_ok() { String::new() } else { std::env::var("POCZTA_DRAG").unwrap_or_default() };
            let n: Vec<f32> = script.split([',', ':']).filter_map(|x| x.trim().parse().ok()).collect();
            if let [x1, y1, x2, y2] = n[..] {
                let (a, b) = (egui::pos2(x1, y1), egui::pos2(x2, y2));
                let press = |pos, pressed| egui::Event::PointerButton { pos, button: egui::PointerButton::Primary, pressed, modifiers: Default::default() };
                let release = if a == b { 32 } else { 60 };
                match self.frames {
                    f if f == release && std::env::var("POCZTA_DRAG_DROP").is_ok() => raw.events.push(press(b, false)),
                    30 => raw.events.push(egui::Event::PointerMoved(a)),
                    31 => raw.events.push(press(a, true)),
                    f @ 32..=51 => raw.events.push(egui::Event::PointerMoved(a + (b - a) * ((f - 31) as f32 / 20.0))),
                    _ => {}
                }
            }
            // POCZTA_TYPE: then types this text (POCZTA_TYPE_ENTER: and presses Enter)
            if let Some(text) = std::env::var("POCZTA_TYPE").ok().filter(|_| !script.is_empty()) {
                match self.frames {
                    40 => raw.events.push(egui::Event::Text(text)),
                    45 if std::env::var("POCZTA_TYPE_ENTER").is_ok() => {
                        for pressed in [true, false] {
                            raw.events.push(egui::Event::Key { key: egui::Key::Enter, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
                        }
                    }
                    _ => {}
                }
            }
            // POCZTA_KEY=ArrowDown: that key (by its egui name) is pressed once (never with POCZTA_SHOT_REAL)
            if let Some(key) = std::env::var("POCZTA_KEY").ok().and_then(|k| egui::Key::from_name(&k)).filter(|_| self.frames == 45 && std::env::var("POCZTA_SHOT_REAL").is_err()) {
                for pressed in [true, false] {
                    raw.events.push(egui::Event::Key { key, physical_key: None, pressed, repeat: false, modifiers: Default::default() });
                }
            }
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let _timer = FrameTimer { start: std::time::Instant::now(), first: self.drawn == 0, opened: self.opened };
        self.drawn += 1;
        let _whole = crate::prof::span("frame (all)");
        {
            // speed measuring: the sums go to the log every 3 seconds
            use std::sync::atomic::{AtomicU64, Ordering};
            static LAST: AtomicU64 = AtomicU64::new(0);
            let now = self.opened.elapsed().as_secs() / 3;
            if LAST.swap(now, Ordering::Relaxed) != now {
                crate::prof::report();
                if std::env::var("POCZTA_PROFILE").is_ok() {
                    crate::diag::mem("now");
                }
            }
        }
        self.bench_step(&ctx);
        // closing the window puts the app into the tray (checked here too: the request arrives
        // with the screen's own input)
        self.close_to_tray(&ctx);
        self.web_target = None;
        self.read_painted = None;
        if self.loading_screen(ui) { return; }
        if self.preview.is_some() {
            // only the newest messages: to look at until the whole mailbox is in (anything done
            // to them now would be lost when it takes their place)
            ui.disable();
            let _ = self.mail_view.keys();
        }
        // the same for the main window (the keyboard back from the email view)
        if self.main_hwnd.is_some_and(|h| focus_state(h) == "this window") && !ctx.input(|i| i.focused) {
            ctx.input_mut(|i| i.focused = true);
        }
        self.nav_test_step(&ctx);
        {
            let _p = crate::prof::span("refresh caches");
            // clicks and keys (not mere mouse moves) may change messages, now or in the frame after
            let input = ctx.input(|i| i.events.iter().any(|e| !matches!(e, egui::Event::PointerMoved(_) | egui::Event::MouseMoved(_))));
            if input || self.input_last {
                self.touched = true;
            }
            self.input_last = input;
            self.refresh_caches();
        }
        if self.preview.is_none() {
            self.take_dropped_files(&ctx);
            self.keyboard(&ctx);
        }

        egui::Panel::top("top")
            .frame(Frame::new().fill(BG()).inner_margin(Margin { left: 8, right: 4, top: 6, bottom: 6 }))
            .show_separator_line(true)
            .show(ui, |ui| {
                let _p = crate::prof::span("top bar");
                self.top_bar(ui)
            });


        self.outbox_panel(ui);
        let nav_limit = if self.module == Module::Mail && self.show_side {
            (ui.available_width() - 624.0).clamp(150.0, 380.0)
        } else { 380.0 };
        let nav = egui::Panel::left("nav")
            .default_size(self.prefs.nav_width)
            .size_range(150.0..=nav_limit)
            .resizable(true)
            .frame(Frame::new().fill(BG()).inner_margin(Margin { left: 6, right: 6, top: 0, bottom: 0 }))
            .show(ui, |ui| {
                let _p = crate::prof::span("left bar");
                self.nav_bar(ui)
            });
        if !minimized_or_tiny(&ctx) && (nav_limit == 380.0 || nav.response.rect.width() < nav_limit) {
            self.prefs.nav_width = nav.response.rect.width();
        }
        // Reserve room for the list and the reader using this frame's actual width.
        let max_side = if self.module == Module::Mail { (ui.available_width() - 380.0).min(420.0) } else { 420.0 };
        if self.show_side && max_side >= 240.0 {
            let side = egui::Panel::right("side")
                .default_size(self.prefs.side_width)
                .size_range(240.0..=max_side)
                .frame(Frame::new().fill(BG()))
                .show(ui, |ui| {
                    let _p = crate::prof::span("calendar side");
                    self.side_bar(ui)
                });
            if !minimized_or_tiny(&ctx) && (max_side == 420.0 || side.response.rect.width() < max_side) {
                self.prefs.side_width = side.response.rect.width();
            }
        } else {
            // Folded calendar: a slim strip at the edge; one click brings it back.
            egui::Panel::right("side-folded")
                .exact_size(38.0)
                .resizable(false)
                .frame(Frame::new().fill(BG()))
                .show(ui, |ui| {
                    ui.add_space(8.0);
                    ui.vertical_centered(|ui| {
                        if fold_button(ui, false).on_hover_text(t!("core.app.show_calendar")).clicked() {
                            self.show_side = true;
                            self.save_now = true;
                        }
                        ui.add_space(6.0);
                        let (r, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, CornerRadius::same(4), HOVER());
                        }
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, "📅", FontId::proportional(17.0), MUTED());
                        if resp.on_hover_text(t!("core.app.show_calendar")).clicked() {
                            self.show_side = true;
                            if self.side_mode == SideMode::History {
                                self.side_mode = SideMode::Day;
                            }
                            self.save_now = true;
                        }
                        // the history with the person of the open message, as in the bar's third tab
                        let (r, resp) = ui.allocate_exact_size(Vec2::splat(30.0), Sense::click());
                        if resp.hovered() {
                            ui.painter().rect_filled(r, CornerRadius::same(4), HOVER());
                        }
                        ui.painter().text(r.center(), Align2::CENTER_CENTER, ic::HISTORY, FontId::proportional(17.0), MUTED());
                        if resp.on_hover_text(t!("ui.history.tip")).clicked() {
                            self.show_side = true;
                            self.side_mode = SideMode::History;
                            self.save_now = true;
                        }
                    });
                });
        }
        match self.module {
            Module::Mail => {
                // Resizing or opening the calendar must not reduce the HTML viewport to zero.
                let max_list = (ui.available_width() - 160.0).clamp(200.0, 520.0);
                let list = egui::Panel::left("list")
                    .default_size(self.prefs.list_width)
                    .size_range(260.0_f32.min(max_list)..=max_list)
                    .frame(Frame::new().fill(BG()))
                    .show(ui, |ui| {
                        let _p = crate::prof::span("message list");
                        self.message_list(ui)
                    });
                if !minimized_or_tiny(&ctx) {
                    if list.response.rect.width() < max_list || max_list == 520.0 {
                        self.prefs.list_width = list.response.rect.width();
                    }
                }
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG()))
                    .show(ui, |ui| {
                        let _p = crate::prof::span("reading pane");
                        self.reading_pane(ui)
                    });
            }
            Module::Contacts => {
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG()).inner_margin(Margin::symmetric(14, 10)))
                    .show(ui, |ui| self.contacts_main(ui));
            }
            Module::Chat => {
                egui::CentralPanel::default().frame(Frame::new().fill(BG())).show(ui, |ui| {
                    let _p = crate::prof::span("chat");
                    self.chat_main(ui)
                });
            }
            Module::Calendar => {
                egui::CentralPanel::default()
                    .frame(Frame::new().fill(BG()).inner_margin(Margin::symmetric(14, 10)))
                    .show(ui, |ui| {
                        let today = Local::now().date_naive();
                        let title = match self.cal_view {
                            CalView::Month => i18n::month_year(self.cal_day),
                            CalView::Week => {
                                let s = calendar::week_start(self.cal_day);
                                let e = s + Duration::days(6);
                                format!("{} – {} {}", i18n::day_month(s), i18n::day_month(e), e.year())
                            }
                        };
                        ui.label(RichText::new(title).font(semibold(18.0)).color(TEXT()));
                        ui.add_space(6.0);
                        let act = match self.cal_view {
                            CalView::Month => calendar::month_grid(ui, &self.store, self.cal_day, today),
                            CalView::Week => calendar::week_grid(ui, &self.store, self.cal_day, today),
                        };
                        if let Some(a) = act {
                            self.cal_action(a);
                        }
                    });
            }
        }

        self.composers_ui(&ctx);
        self.readers_ui(&ctx);
        self.previews_ui(&ctx);
        self.account_ui(&ctx);
        self.rules_window(&ctx);
        self.rule_editor_ui(&ctx);
        self.diag_ui(&ctx);
        self.side_settings_ui(&ctx);
        self.extra_account_ui(&ctx);
        if !self.account_open { self.sig_panel = None; }
        if self.extra_edit.is_none() { self.extra_sig_panel = None; }
        if self.rules_open || self.rule_edit.is_some() || self.diag_open {
            if let Some(panel) = &mut self.sig_panel { panel.hide(); }
        }
        self.editor_ui(&ctx);
        window_edges(ui);
        self.toast(&ctx);
        self.flash_ui(&ctx);
        // The browser view sits on top of everything, so it steps aside while a menu or dialog is open.
        // (and in the background: an open writing window keeps the screen drawn, but the view stays closed)
        let covered = self.reader_covered();
        let want = if covered {
            None
        } else {
            self.web_target.and_then(|(id, r)| {
                self.msg(id).cloned().map(|mut m| {
                    if let Some(page) = self.translations.get(&id).filter(|_| self.show_translated.contains(&id)) {
                        m.html_path = page.clone();
                    }
                    (m, r)
                })
            })
        };
        // A picture of the email arrived: ready to be shown under menus.
        let fresh = self.mail_view.shot.lock().ok().and_then(|mut g| g.take());
        if let Some((sid, png)) = fresh {
            if let Ok(img) = image::load_from_memory(&png) {
                let img = img.to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let tex = ctx.load_texture("mail-shot", egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw()), egui::TextureOptions::LINEAR);
                self.mail_shot = Some((sid, tex));
            }
        }
        // A menu open over the email: the browser view (always on top of the app's own drawing)
        // gives way to its picture, so the menu lies over the email and nothing moves. Without
        // a picture yet, the view steps aside for a moment.
        let menu = ctx.any_popup_open();
        let want = match want {
            Some((m, r)) if menu => {
                let menus: Vec<Rect> = ctx.memory(|mem| {
                    mem.areas()
                        .visible_layer_ids()
                        .into_iter()
                        .filter(|l| l.order == egui::Order::Foreground && l.id != id("sync-toast") && l.id != id("window-outline"))
                        .filter_map(|l| mem.area_rect(l.id))
                        .collect()
                });
                let over = menus.iter().any(|p| p.intersects(r));
                if !over {
                    Some((m, r))
                } else if self.mail_shot.as_ref().is_some_and(|(sid, _)| *sid == m.id) {
                    None
                } else {
                    let free = menus.iter().fold(r, |area, p| beside(area, p.expand(4.0)));
                    (free.width() >= 120.0 && free.height() >= 80.0).then_some((m, free))
                }
            }
            other => other,
        };
        if menu != self.menu_open {
            self.menu_open = menu;
            ctx.request_repaint();
        }
        // pictures kept fresh: when the email is shown and the pointer moves over the app's
        // own part (on its way to a button or a list), at most about once a second
        if !menu && want.is_some() && self.mail_view.shown().is_some() && ctx.input(|i| i.pointer.is_moving()) {
            self.mail_view.capture();
        }
        let p_web = crate::prof::span("mail view (browser)");
        self.mail_view.sync(frame, want.as_ref().map(|(m, r)| (m, *r)));
        drop(p_web);
        if self.preview.is_none() {
            self.read_after_a_while(&ctx, covered);
        }
        self.bench_present(&ctx);
        self.apply_actions();
        self.screenshot_step(&ctx);

    }

    /// Runs before every screen and also while the window is minimized: news from the network,
    /// saving, the regular check for new mail, the tray icon, and closing → minimizing.
    fn logic(&mut self, ctx: &egui::Context, frame: &mut eframe::Frame) {
        self.poll_loading(frame);
        self.poll_reopen();
        self.poll_signature_save();
        if self.quit_after_signature {
            if self.sig_edit.as_ref().is_some_and(|e| e.save_failed) {
                self.quit_after_signature = false;
                self.show_window(ctx);
            } else {
                self.quit();
            }
        }
        {
            let _p = crate::prof::span("poll network");
            self.poll_net();
        }
        self.poll_ai_drafts();
        self.poll_agent_asks();
        // agent access switched on, but Tailscale wasn't up yet: tried again now and then
        if std::env::var_os("POCZTA_OFFLINE").is_none() && self.prefs.mcp_on && self.hub.addr.is_none() && self.loading.is_none() && !self.read_only {
            if self.agents_tried.elapsed().as_secs() >= 60 {
                self.start_agents();
            }
            ctx.request_repaint_after(std::time::Duration::from_secs(60));
        }
        let done: Vec<(u64, Result<String, String>)> = self.translating.iter().filter_map(|(id, rx)| rx.try_recv().ok().map(|r| (*id, r))).collect();
        for (id, res) in done {
            self.translating.remove(&id);
            match res {
                Ok(page) => {
                    self.translations.insert(id, page);
                    self.show_translated.insert(id);
                    self.mail_view.reload();
                }
                Err(e) => {
                    crate::diag::log(format!("translation: {e}"));
                    self.translate_error = Some((id, e));
                }
            }
            self.touched = true;
        }
        let checked: Vec<(u64, crate::phish::Check)> = self.phish_checking.iter().filter_map(|(id, rx)| rx.try_recv().ok().map(|r| (*id, r))).collect();
        for (id, mut c) in checked {
            self.phish_checking.remove(&id);
            if c.verdict.is_err() {
                // (only that it failed: a proxy's error can quote the request, i.e. the email)
                crate::diag::log("phishing check failed");
            }
            // a header read before stays when this time it could not be read
            if c.auth.is_empty() {
                if let Some(old) = self.phish_checks.get(&id) {
                    c.auth = old.auth.clone();
                }
            }
            self.phish_checks.insert(id, c);
        }
        self.update_badges(frame);
        if std::env::var("POCZTA_START").as_deref() == Ok("google-scopes") && self.loading.is_none() && self.store.account.oauth_scopes.is_empty() {
            // test picture: signed in with Google for the mail only (calendar and contacts not allowed yet)
                        let a = &mut self.store.account;
            a.use_oauth = true;
            a.oauth_refresh_token = "test".into();
            a.oauth_client_id = "test.apps.googleusercontent.com".into();
            a.email = "jan.kowalski@example.com".into();
            a.oauth_scopes = "https://mail.google.com/ openid email profile".into();
        }
        if self.shot.is_some() && std::env::var("POCZTA_START").as_deref() == Ok("phish") && self.loading.is_none() {
            // test picture: a fake bank email, what the app found and the AI's answer (no network)
            if let Some(id) = self.selected.filter(|id| !self.phish_checks.contains_key(id)) {
                if let Some(m) = self.msg_mut(id) {
                    m.from_name = "PayPal service@paypal.com".into();
                    m.from_addr = "security@paypa1-verify.example".into();
                    m.auth = "spf=fail dkim=none dmarc=fail".into();
                }
                let reasons = if crate::i18n::is_pl() {
                    vec!["Nadawca podszywa się pod PayPal z obcej domeny".to_string(), "Presja czasu: „konto zostanie zablokowane w 24 godziny”".to_string()]
                } else {
                    vec!["The sender poses as PayPal from another domain".to_string(), "Time pressure: “your account will be locked in 24 hours”".to_string()]
                };
                let verdict = Ok(crate::phish::Verdict { level: crate::phish::Level::Phishing, reasons });
                self.phish_checks.insert(id, crate::phish::Check { auth: String::new(), injected: false, verdict });
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("translate") && self.loading.is_none() && self.clock() > 3.0 {
            use std::sync::atomic::{AtomicBool, Ordering};
            static ASKED: AtomicBool = AtomicBool::new(false);
            if !ASKED.swap(true, Ordering::Relaxed) {
                // test: the message shown, translated
                if let Some(id) = self.selected {
                    self.actions.push(Action::Translate(id));
                }
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("resend") && self.loading.is_none() {
            use std::sync::atomic::{AtomicBool, Ordering};
            static SENT: AtomicBool = AtomicBool::new(false);
            if !SENT.swap(true, Ordering::Relaxed) {
                // test: a sent message opened to be sent again
                if let Some(id) = self.store.messages.iter().find(|m| m.folder == Folder::Sent).map(|m| m.id) {
                    self.actions.push(Action::SendAgain(id));
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("noreply") && self.loading.is_none() {
            use std::sync::atomic::{AtomicU8, Ordering};
            static STEP: AtomicU8 = AtomicU8::new(0);
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
            if STEP.load(Ordering::Relaxed) == 0 {
                // test: the list without replies, the first one marked as needing no reply later
                STEP.store(1, Ordering::Relaxed);
                self.view = MailView::NoReply;
                self.selected = self.visible_ids().first().copied();
            } else if STEP.load(Ordering::Relaxed) == 1 && self.clock() > 25.0 {
                STEP.store(2, Ordering::Relaxed);
                crate::diag::log(format!("noreplytest: before {} waiting", self.visible_ids().len()));
                self.selected = self.visible_ids().first().copied();
                if let Some(id) = self.selected {
                    self.actions.push(Action::NoReplyNeeded(id, true));
                }
            } else if STEP.load(Ordering::Relaxed) == 2 && self.clock() > 27.0 {
                STEP.store(3, Ordering::Relaxed);
                crate::diag::log(format!("noreplytest: after {} waiting", self.visible_ids().len()));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("flash") && self.loading.is_none() && self.clock() > 3.0 && self.flash.is_none() {
            use std::sync::atomic::{AtomicBool, Ordering};
            static SHOWN: AtomicBool = AtomicBool::new(false);
            if !SHOWN.swap(true, Ordering::Relaxed) {
                // test picture: the note after copying a link
                self.flash(&t!("ui.settings.ai_link_copied"));
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("htmlfirst") && self.loading.is_none() && self.clock() > 6.0 {
            use std::sync::atomic::{AtomicBool, Ordering};
            static PRESSED: AtomicBool = AtomicBool::new(false);
            if self.selected.is_some_and(|id| self.mail_view.bench_content_ready(id)) && !PRESSED.swap(true, Ordering::Relaxed) {
                // test: Delete pressed inside the email (first: how many of its links are marked
                // as opening another site than they show; the test page has 2 such of 4)
                crate::diag::log(format!("keytest: selected before {:?}", self.selected));
                self.mail_view.run_js("pzSend('marked-'+document.querySelectorAll('.pz-warn').length);setTimeout(function(){document.body.dispatchEvent(new KeyboardEvent('keydown',{key:'Delete',bubbles:true}))},400)");
            }
        }
        if let Ok(file) = std::env::var("POCZTA_PREVIEW_TEST") {
            // test picture: an attachment in its preview window
            if self.previews.is_empty() && self.loading.is_none() && self.clock() > 2.0 {
                use std::sync::atomic::{AtomicBool, Ordering};
                static DONE: AtomicBool = AtomicBool::new(false);
                if !DONE.swap(true, Ordering::Relaxed) {
                    let key = self.next_key;
                    self.next_key += 1;
                    let name = std::path::Path::new(&file).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.previews.push(PreviewWin { key, msg: 0, index: 0, name, path: file, web: None, failed: false, tries: 0, last: None });
                }
            }
        }
        if std::env::var("POCZTA_START").as_deref() == Ok("menu") && self.loading.is_none() && self.clock() > 3.0 && self.mail_shot.is_none() {
            // test: a picture of the email taken before the menu opens (as when the pointer moves)
            self.mail_view.capture();
        }
        if matches!(std::env::var("POCZTA_START").as_deref(), Ok("menu") | Ok("htmlfirst")) && self.loading.is_none() {
            use std::sync::atomic::{AtomicBool, Ordering};
            static SET: AtomicBool = AtomicBool::new(false);
            if !SET.swap(true, Ordering::Relaxed) {
                // test: the shown message as a formatted email, with the menu opened over it later
                // (its script and its `onerror=` must not run: each would say so in the log as a key;
                // nor may its refresh to the app's own key address delete the message: the log
                // says it was refused, and only the one Delete of the key test follows)
                let page = "<html><head><meta http-equiv='refresh' content='0;url=poczta-key://delete'></head><body style='font-family:Segoe UI;margin:24px'><script>pzSend('email-script')</script><img src='x:' style='display:none' onerror=\"pzSend('email-attribute')\"><h2>Asystent Farmaceuty</h2><p style='color:#1e6fd9'>Ta treść powinna być widoczna obok otwartego menu.</p><p><a href='https://evil.example/login'>www.mojbank.pl</a> · <a href='https://www.mojbank.pl/x'>mojbank.pl</a> · <a href='https://drive.example/f'>raport.pdf</a> · <a href='https://a.b.com.pl/'>https://c.d.com.pl/x</a></p><p>".to_string() + &"Linia tekstu. ".repeat(80) + "</p></body></html>";
                let file = crate::model::cache_put(page.as_bytes(), "html");
                let first = self.visible_ids().first().copied();
                if let Some(m) = first.and_then(|id| self.msg_mut(id)) {
                    m.html_path = file;
                }
                self.selected = first;
                self.mail_view.reload(); // (the message may be shown already, with its own text)
                self.touched = true;
                self.read_only = true; // the swapped text is never saved into the test's mailbox
            }
            ctx.request_repaint_after(std::time::Duration::from_millis(300));
        }
        self.gcal_tick();
        self.meeting_reminders();
        self.book_tick();
        self.chat_tick();
        if std::env::var("POCZTA_NOTIFY_TEST").is_ok() {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
        if std::env::var("POCZTA_NOTIFY_TEST").as_deref() == Ok("min2") && self.loading.is_none() && self.clock() > 2.0 {
            use std::sync::atomic::{AtomicBool, Ordering};
            static MINIMIZED: AtomicBool = AtomicBool::new(false);
            if !MINIMIZED.swap(true, Ordering::Relaxed) {
                // test: minimized first, the mail comes a few seconds later
                ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
            }
        }
        if std::env::var("POCZTA_NOTIFY_TEST").is_ok() && self.loading.is_none() && self.clock() > if std::env::var("POCZTA_NOTIFY_TEST").as_deref() == Ok("min2") { 6.0 } else { 2.0 } {
            use std::sync::atomic::{AtomicBool, Ordering};
            static DONE: AtomicBool = AtomicBool::new(false);
            if !DONE.swap(true, Ordering::Relaxed) {
                // as if two messages came: the newest unread (or newest) mail of the inbox
                let mut ids: Vec<(NaiveDateTime, u64)> = self.store.messages.iter().filter(|m| m.folder == Folder::Inbox).map(|m| (m.date, m.id)).collect();
                ids.sort();
                let ids: Vec<u64> = ids.iter().rev().take(2).map(|x| x.1).collect();
                if std::env::var("POCZTA_NOTIFY_TEST").as_deref() == Ok("min") {
                    ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(true));
                }
                self.new_mail(ids);
            }
        }
        // a click on the note about new mail: the window in front with the newest new message
        if self.popup_click.1.try_iter().count() > 0 {
            if let Some(p) = self.popup.take() {
                self.show_window(ctx);
                if let Some(day) = p.day {
                    self.module = Module::Calendar;
                    self.cal_day = day;
                    self.mini_shown = day;
                } else if let Some(space) = p.chat {
                    self.module = Module::Chat;
                    self.chat_open(space);
                } else {
                    self.module = Module::Mail;
                    self.view = MailView::Folder(Folder::Inbox);
                    self.search.clear();
                    if let Some(id) = p.ids.first() {
                        self.actions.push(Action::Select(*id));
                    }
                }
            }
        }
        self.poll_topics();
        self.check_signature();
        self.flush_ops();
        let allow_download = self.store.account.can_connect() && self.store.has_real_mail && std::env::var_os("POCZTA_OFFLINE").is_none();
        if self.loading.is_none() {
            let _p = crate::prof::span("search upkeep");
            self.finder.tick(&self.store.messages, self.struct_sig, &self.search, allow_download, ctx);
        }
        self.poll_snapshots();
        self.auto_sync();
        self.check_outbox();
        self.watch_inbox();
        self.install_update(ctx);
        self.background_memory(ctx);
        if self.save_now {
            self.save_now = false;
            if let Some(storage) = frame.storage_mut() {
                self.save_to(Some(storage));
                storage.flush();
            } else {
                self.save_to(None);
            }
        }
        // speed test of closing: the app closes itself after the given time
        if let Some(ms) = std::env::var("POCZTA_CLOSE_AFTER_MS").ok().and_then(|v| v.parse::<u128>().ok()) {
            if self.opened.elapsed().as_millis() > ms && self.loading.is_none() {
                crate::diag::log("closing: asked to close");
                self.quit();
            }
            ctx.request_repaint_after(std::time::Duration::from_millis((ms.saturating_sub(self.opened.elapsed().as_millis()) as u64).clamp(50, 60_000)));
        }
        // the window itself, once: the program's icon on it right away (see `set_window_icon`)
        #[cfg(windows)]
        if self.main_hwnd.is_none() {
            use raw_window_handle::{HasWindowHandle, RawWindowHandle};
            if let Ok(RawWindowHandle::Win32(h)) = frame.window_handle().map(|h| h.as_raw()) {
                self.main_hwnd = Some(h.hwnd.get());
                set_window_icon(h.hwnd.get());
            }
        }
        // the tray icon (or the program started again): show the window again, or quit for good
        if SHOW_REQUESTED.swap(false, std::sync::atomic::Ordering::Relaxed) {
            self.show_window(ctx);
            // (started again with an email file: it opens in a window of its own, see `files_read`)
            self.open_files();
        }
        self.files_read();
        // (eframe shows the window after its first frame: started into the tray, hidden then,
        // once — unless it was asked to show meanwhile)
        if self.start_hidden && self.drawn >= 1 {
            self.start_hidden = false;
            self.hide_window(ctx);
        }
        if self.shown_by_mail && !ctx.input(|i| i.viewport().minimized.unwrap_or(true)) {
            self.shown_by_mail = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
        }
        if self.focus_pending && !ctx.input(|i| i.viewport().minimized.unwrap_or(true)) {
            self.focus_pending = false;
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
            if let Some(h) = self.main_hwnd {
                bring_to_front(h);
            }
        }
        while let Ok(t) = self.tray_rx.try_recv() {
            match t {
                TrayMsg::Show => self.show_window(ctx),
                TrayMsg::Toggle if !self.hidden && !ctx.input(|i| i.viewport().minimized.unwrap_or(false)) && self._tray.is_some() => self.hide_window(ctx),
                TrayMsg::Toggle => self.show_window(ctx),
                TrayMsg::Quit => self.quit(),
            }
        }
        self.close_to_tray(ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        let t = std::time::Instant::now();
        self.save_to(Some(storage));
        crate::diag::took("app: save (automatic or on closing)", t, "");
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Everything is saved by now (the toolkit saves just before this). Taking apart tens of
        // thousands of messages in memory and the browser view one by one only kept the window
        // on screen for another second or two, so the app ends here and Windows frees it all.
        // the database is closed properly (else it checks itself on the next start)
        self.finder.wait_saved();
        let t = std::time::Instant::now();
        if !self.queue_save_error && !self.read_only && self.pending_saves.is_empty()
            && self.pending_cancellations.is_empty() && self.shot.is_none()
            && self.store.deliveries.values().any(|d| matches!(d, crate::model::Delivery::Waiting(_))) {
            if let Some(db) = &self.db {
                if let Err(e) = db.allow_resume() { crate::diag::log(format!("queue paused: {e}")); }
            }
        }
        let closed = self.db.take().is_some_and(|d| d.close());
        crate::diag::took("closing: database closed", t, if closed { "" } else { "NOT closed (still in use)" });
        let t = std::time::Instant::now();
        if crate::chat::close() {
            crate::diag::took("closing: chat database closed", t, "");
        }
        crate::diag::log("closing: saved, ending the app");
        std::process::exit(0);
    }

    /// The app remembers its own layout (see `Prefs`), so the toolkit's separate copy of
    /// panel sizes isn't kept; one source of truth means the layout always comes back as left.
    fn persist_egui_memory(&self) -> bool {
        false
    }
}

/// Notes slow screen redraws (and how long the first one took) in the diagnostics log.
struct FrameTimer {
    start: std::time::Instant,
    first: bool,
    opened: std::time::Instant,
}

impl Drop for FrameTimer {
    fn drop(&mut self) {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NOTED: AtomicU64 = AtomicU64::new(0);
        let ms = self.start.elapsed().as_millis() as u64;
        if self.first {
            crate::diag::log(format!("startup: first screen drawn in {ms} ms, {} ms after opening", self.opened.elapsed().as_millis()));
            return;
        }
        // at most one note every 5 seconds
        let now = self.opened.elapsed().as_secs();
        if ms >= 100 && now >= NOTED.load(Ordering::Relaxed) + 5 {
            NOTED.store(now, Ordering::Relaxed);
            crate::diag::log(format!("slow screen redraw: {ms} ms"));
        }
    }
}

#[cfg(test)]
mod tests {
    /// The autoresponder's reply (the one closest to the message n8n labeled) is not counted as
    /// yours; your own later reply, and replies in unlabeled conversations, still are.
    #[test]
    fn autoresponder_reply_is_not_yours() {
        use chrono::NaiveDate;
        let at = |h: u32, m: u32| NaiveDate::from_ymd_opt(2026, 11, 19).unwrap().and_hms_opt(h, m, 0).unwrap();
        let got = |d| (false, d, "anna@example.com".to_string(), String::new());
        let sent = |d| (true, d, String::new(), "anna@example.com,".to_string());
        // (7: your reply to an earlier mail a minute before this one: the autoresponder's is after it)
        let info: super::sync::TopicInfo = [
            (1, got(at(20, 0))),
            (2, sent(at(20, 1))),
            (3, sent(at(20, 10))),
            (4, got(at(21, 0))),
            (5, sent(at(21, 2))),
            (7, sent(at(19, 59))),
        ]
        .into_iter()
        .collect();
        let map = [("oferta".to_string(), vec![7, 1, 2, 3]), ("faktura".to_string(), vec![4, 5])].into_iter().collect();
        let labeled = [1].into_iter().collect();
        assert_eq!(super::sync::autoresponder_replies(&map, &info, &labeled), [2].into_iter().collect());
        // a labeled message whose reply is not here (yet): your earlier or much later mail is not taken for it
        let far: super::sync::TopicInfo = [(1, got(at(20, 0))), (3, sent(at(19, 50))), (6, sent(at(20, 40)))].into_iter().collect();
        let map = [("oferta".to_string(), vec![1, 3, 6])].into_iter().collect();
        assert!(super::sync::autoresponder_replies(&map, &far, &labeled).is_empty());
        // mail to another person whose address ends the same is not a reply to anna@
        let other: super::sync::TopicInfo = [(1, got(at(20, 0))), (2, (true, at(20, 1), String::new(), "Joanna <joanna@example.com>,".to_string()))].into_iter().collect();
        let map = [("oferta".to_string(), vec![1, 2])].into_iter().collect();
        assert!(super::sync::autoresponder_replies(&map, &other, &labeled).is_empty());
    }

    /// Settings saved before the language choice existed keep the Polish interface; a fresh
    /// install starts in English.
    #[test]
    fn language_of_old_and_new_settings() {
        let old: super::Prefs = ron::from_str("(nav_width: 250.0, dark: true, notify: false)").unwrap();
        assert_eq!(old.lang, "pl");
        assert!(old.dark);
        // crash reports are on unless turned off
        assert!(old.crash_reports);
        assert_eq!(super::Prefs::default().lang, "en");
        let saved = ron::to_string(&super::Prefs { lang: "en".into(), ..Default::default() }).unwrap();
        assert_eq!(ron::from_str::<super::Prefs>(&saved).unwrap().lang, "en");
    }

    /// A Google sign-in replaces only the untouched demo name (or an empty one), never a name
    /// the person typed, even when it equals the demo name.
    #[test]
    fn google_name_replaces_only_the_demo_name() {
        use crate::model::Account;
        let demo = Account::default();
        assert!(demo.takes_google_name());
        let english_demo = Account { display_name: "Alex Newman".into(), email: "alex@example.com".into(), ..Default::default() };
        assert!(english_demo.takes_google_name());
        let chosen = Account { demo_name: false, ..Default::default() };
        assert!(!chosen.takes_google_name());
        let own = Account { display_name: "Maria Lopez".into(), ..Default::default() };
        assert!(!own.takes_google_name());
        let empty = Account { display_name: String::new(), demo_name: false, ..Default::default() };
        assert!(empty.takes_google_name());
        // saved before the flag existed: an untouched demo account still gets its Google name
        let old: Account = ron::from_str("(display_name: \"Aleks Nowicki\", email: \"aleks@example.com\", imap_host: \"\", imap_port: 993, smtp_host: \"\", smtp_port: 587, username: \"\")").unwrap();
        assert!(old.takes_google_name());
    }

    /// A message dragged onto a folder is accepted only where the server gets the same move;
    /// any other drop would change this computer's copy alone.
    #[test]
    fn drops_only_where_the_server_moves_too() {
        use super::list::moves_on_server;
        use crate::model::Folder::*;
        assert!(moves_on_server(Inbox, Archive) && moves_on_server(Inbox, Trash) && moves_on_server(Junk, Inbox) && moves_on_server(Sent, Trash) && moves_on_server(Sent, Junk));
        assert!(!moves_on_server(Archive, Inbox) && !moves_on_server(Inbox, Sent) && !moves_on_server(Drafts, Trash) && !moves_on_server(Inbox, Inbox));
    }

    /// A message of the server is recognized by subject, sender and date only among copies
    /// without a server number: one with its number is never taken over by another message
    /// with the same three, two such messages never merge into one copy, and of several copies
    /// only the one with the same text is taken.
    #[test]
    fn fingerprint_takes_only_copies_without_a_number() {
        use super::sync::{copies_by_fingerprint, fingerprint, take_copy};
        use crate::model::{Folder::*, Message};
        let date = chrono::NaiveDate::from_ymd_opt(2026, 11, 24).unwrap().and_hms_opt(9, 30, 0).unwrap();
        let msg = |folder, uid, body: &str| Message { folder, uid, date, subject: "Faktura".into(), from_addr: "a@example.com".into(), body: body.into(), ..Message::blank() };
        // 0: in the bin with its number; 1, 2: just moved to the bin; 3: sent mail; 4: another
        // account; 5: archived (no number for good)
        let mut other = msg(Trash, None, "");
        other.account = 1;
        let mut here = vec![msg(Trash, Some(7), "A"), msg(Trash, None, "B"), msg(Trash, None, "C"), msg(Sent, None, ""), other, msg(Archive, None, "D")];
        let key = fingerprint("Faktura", "a@example.com", &date);
        let mut bin = copies_by_fingerprint(&here, 0, Trash);
        let mut found = bin.get(&key).cloned().unwrap();
        found.sort();
        assert_eq!(found, vec![1, 2]);
        // of the two, the one with the same text; a text neither has (or none) takes nothing
        let v = bin.get_mut(&key).unwrap();
        assert_eq!(take_copy(&here, v, &msg(Trash, Some(9), "C")), Some(2));
        here[2].uid = Some(9);
        // the one left is taken once, then nothing is left for a third message
        assert_eq!(take_copy(&here, v, &msg(Trash, Some(8), "B")), Some(1));
        assert_eq!(take_copy(&here, v, &msg(Trash, Some(10), "B")), None);
        let mut two = vec![1, 3];
        here[1].uid = None;
        here[3].folder = Trash;
        assert_eq!(take_copy(&here, &mut two, &msg(Trash, Some(11), "E")), None);
        assert_eq!(take_copy(&here, &mut two, &msg(Trash, Some(11), "")), None);
        // a copy that got its number meanwhile is never taken
        here[3].uid = Some(12);
        assert_eq!(take_copy(&here, &mut two, &msg(Trash, Some(11), "E")), None);
        // the same start of text: the attachments tell them apart, or nothing is taken; a copy
        // whose text is on disk must match the original wire bytes
        let long = "Dzień dobry, w załączniku przesyłamy fakturę za listopad. ".repeat(4);
        let with = |files: &[&str]| Message { wire_id: std::num::NonZeroU64::new(1), attachments: files.iter().map(|s| s.to_string()).collect(), ..msg(Trash, None, &long) };
        let mut on_disk = with(&["a.pdf"]);
        on_disk.snippet = crate::model::snippet_of(&on_disk.body);
        on_disk.body.clear();
        on_disk.on_disk = true;
        let twins = vec![on_disk, with(&["b.pdf"])];
        assert_eq!(take_copy(&twins, &mut vec![0, 1], &Message { uid: Some(20), ..with(&["b.pdf"]) }), Some(1));
        assert_eq!(take_copy(&twins, &mut vec![0, 1], &Message { uid: Some(20), ..with(&["a.pdf"]) }), Some(0));
        assert_eq!(take_copy(&twins, &mut vec![0, 1], &Message { uid: Some(20), ..with(&["c.pdf"]) }), None);
        let mut different = with(&["a.pdf"]);
        different.attachment_files.push("other.pdf".into());
        assert_eq!(take_copy(&twins, &mut vec![0], &different), None);
        different.attachment_files.clear();
        different.wire_id = std::num::NonZeroU64::new(2);
        assert_eq!(take_copy(&twins, &mut vec![0], &different), None);
        // A copy in another folder can never consume an incoming message.
        let here = vec![msg(Trash, None, ""), msg(Junk, None, ""), msg(Archive, None, ""), msg(Sent, None, ""), msg(Inbox, None, "")];
        assert_eq!(copies_by_fingerprint(&here, 0, Inbox).remove(&key), Some(vec![4]));
        assert_eq!(copies_by_fingerprint(&here, 0, Sent).remove(&key), Some(vec![3]));
    }

    /// A new folder needs a name of its own: not empty, not the favourites, not one already
    /// there in another letter case.
    #[test]
    fn new_folder_names() {
        use super::sidebar::folder_name;
        let have = vec!["Do zrobienia".to_string()];
        assert_eq!(folder_name("  Faktury ", &have).as_deref(), Some("Faktury"));
        assert_eq!(folder_name("   ", &have), None);
        assert_eq!(folder_name("do ZROBIENIA", &have), None);
        assert_eq!(folder_name("ulubione", &have), None);
        // Gmail's own names and labels it would not give back as sent
        for bad in ["Inbox", "[Gmail]/Spam", "a\"b", "back\\slash", "/x", "x/"] {
            assert_eq!(folder_name(bad, &have), None, "{bad}");
        }
        assert_eq!(folder_name("Klienci/Pilne", &have).as_deref(), Some("Klienci/Pilne"));
        // a folder takes in its label however an account spells it
        use super::list::same_label;
        assert!(same_label("Ważne", "WAŻNE") && same_label("faktury", "Faktury") && !same_label("Faktury", "Faktura"));
        // and however the tag list shows it: emoji and extra spaces left out
        assert!(same_label("📌 Do zrobienia", "Do zrobienia") && same_label("Do  zrobienia ✅", "do zrobienia") && same_label("Do\u{a0}zrobienia", "Do zrobienia"));
        assert!(!same_label("📌", "⭐") && !same_label("n8n/Do zrobienia", "Do zrobienia") && !same_label("Dozrobienia", "Do zrobienia"));
        assert_eq!(folder_name("✅ do zrobienia", &have), None);
        assert_eq!(folder_name("⭐ Ulubione", &have), None);
    }
}
