//! Speed measuring (only when POCZTA_PROFILE is set): how long each part of a screen redraw
//! takes, summed up every few seconds into the diagnostics log.

use sha2::{Digest, Sha256};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("POCZTA_PROFILE").is_ok())
}

/// name → (total ms, times, longest ms)
static ACC: Mutex<Vec<(&'static str, f64, u32, f64)>> = Mutex::new(Vec::new());

pub struct Span(&'static str, Instant);

impl Drop for Span {
    fn drop(&mut self) {
        let ms = self.1.elapsed().as_secs_f64() * 1000.0;
        if let Ok(mut a) = ACC.lock() {
            match a.iter_mut().find(|x| x.0 == self.0) {
                Some(x) => {
                    x.1 += ms;
                    x.2 += 1;
                    x.3 = x.3.max(ms);
                }
                None => a.push((self.0, ms, 1, ms)),
            }
        }
    }
}

/// Measures until the returned value is dropped.
pub fn span(name: &'static str) -> Option<Span> {
    on().then(|| Span(name, Instant::now()))
}

/// Writes the sums to the log and starts over.
pub fn report() {
    if !on() {
        return;
    }
    let Ok(mut a) = ACC.lock() else { return };
    let mut v = std::mem::take(&mut *a);
    v.sort_by(|x, y| y.1.partial_cmp(&x.1).unwrap_or(std::cmp::Ordering::Equal));
    for (name, total, n, max) in v {
        crate::diag::log(format!("profile {name}: {:.2} ms per call, longest {:.1} ms, {n} calls", total / n as f64, max));
    }
}

pub const READER_LIMIT: usize = 100;
const SCROLL_TIME: std::time::Duration = std::time::Duration::from_secs(5);
const REST_TIME: std::time::Duration = std::time::Duration::from_secs(120);
const OPEN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Default)]
struct ReaderBench {
    phase: ReaderPhase,
    ids: std::collections::VecDeque<u64>,
    presented: Vec<(u64, &'static str)>,
    last_attempt: Option<u64>,
    restoring: bool,
    viewport: [u32; 3],
    renderer: &'static str,
    selected: Option<(u64, Instant)>,
    opens: Vec<f64>,
    memory: [u64; 3],
    intervals: Vec<f64>,
    last_frame: Option<Instant>,
    last_step_frame: Option<u64>,
    last_scroll_frame: Option<u64>,
    scroll_range: Option<(f32, f32)>,
}

#[derive(Default)]
enum ReaderPhase {
    #[default]
    Start,
    Reading,
    Scrolling(Instant),
    Rest(Instant),
    Report,
    Done,
}

thread_local! {
    static READER: std::cell::RefCell<ReaderBench> = std::cell::RefCell::default();
}

pub fn reader_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        benchmark_enabled("reader", std::env::var("POCZTA_BENCH").ok().as_deref(),
            std::env::var_os("POCZTA_OFFLINE").is_some(), std::env::var_os("POCZTA_DATA_DIR").is_some())
    })
}

pub fn legacy_bench_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        benchmark_enabled("1", std::env::var("POCZTA_BENCH").ok().as_deref(),
            std::env::var_os("POCZTA_OFFLINE").is_some(), std::env::var_os("POCZTA_DATA_DIR").is_some())
    })
}

fn benchmark_enabled(mode: &str, requested: Option<&str>, offline: bool, test_directory: bool) -> bool {
    requested == Some(mode) && offline && test_directory
}

#[test]
fn benchmarks_require_an_explicit_mode_and_an_isolated_mailbox() {
    for mode in ["reader", "1"] {
        assert!(benchmark_enabled(mode, Some(mode), true, true));
        assert!(!benchmark_enabled(mode, Some(mode), false, true));
        assert!(!benchmark_enabled(mode, Some(mode), true, false));
        for other in [None, Some("READER"), Some("reader "), Some("0")] {
            assert!(!benchmark_enabled(mode, other, true, true));
        }
    }
}

pub fn reader_needs_ids() -> bool {
    READER.with_borrow(|bench| matches!(bench.phase, ReaderPhase::Start))
}

pub fn reader_step(
    ctx: &eframe::egui::Context,
    ids: Option<impl IntoIterator<Item = u64>>,
) -> Option<u64> {
    READER.with_borrow_mut(|bench| {
        let frame = ctx.cumulative_frame_nr();
        if bench.last_step_frame.replace(frame) == Some(frame) {
            return None;
        }
        let now = Instant::now();
        let scale = ctx.pixels_per_point();
        let size = ctx.viewport_rect().size() * scale;
        let viewport = [size.x.round() as u32, size.y.round() as u32, scale.to_bits()];
        if let ReaderPhase::Start = bench.phase {
            bench.ids.extend(ids?.into_iter().take(READER_LIMIT));
            if bench.ids.len() < 2 {
                crate::diag::log("bench reader: at least two complete messages needed in the current view");
                bench.phase = ReaderPhase::Done;
                return None;
            }
            bench.renderer = if std::env::var_os("POCZTA_BLITZ").is_some() { "blitz" } else { "webview2" };
            bench.viewport = viewport;
            bench.memory[0] = crate::diag::mem_mb();
            bench.phase = ReaderPhase::Reading;
        } else if !matches!(bench.phase, ReaderPhase::Done) && bench.viewport != viewport {
            crate::diag::log("bench reader: window size or scale changed during the run");
            bench.phase = ReaderPhase::Done;
            return None;
        }
        match bench.phase {
            ReaderPhase::Reading => {
                if let Some((_, at)) = bench.selected {
                    if at.elapsed() >= OPEN_TIMEOUT {
                        bench.selected = None;
                        crate::diag::log("bench reader: skipped a message after waiting for content");
                        ctx.request_repaint();
                    } else {
                        ctx.request_repaint_after(OPEN_TIMEOUT.saturating_sub(at.elapsed()));
                    }
                    return None;
                }
                if let Some(id) = bench.ids.pop_front() {
                    bench.last_attempt = Some(id);
                    bench.selected = Some((id, now));
                    ctx.request_repaint();
                    return Some(id);
                }
                if bench.opens.len() < 2 {
                    crate::diag::log("bench reader: fewer than two messages could be read");
                    bench.phase = ReaderPhase::Done;
                    return None;
                }
                let last = bench.presented.last()?.0;
                if bench.last_attempt != Some(last) {
                    if bench.restoring {
                        crate::diag::log("bench reader: could not restore the measured message for scrolling");
                        bench.phase = ReaderPhase::Done;
                        return None;
                    }
                    bench.restoring = true;
                    bench.selected = Some((last, now));
                    ctx.request_repaint();
                    return Some(last);
                }
                bench.memory[1] = crate::diag::mem_mb();
                bench.phase = ReaderPhase::Scrolling(now);
                ctx.request_repaint();
            }
            ReaderPhase::Scrolling(_) => ctx.request_repaint(),
            ReaderPhase::Rest(start) => {
                let elapsed = now.duration_since(start);
                if elapsed >= REST_TIME {
                    bench.memory[2] = crate::diag::mem_mb();
                    bench.phase = ReaderPhase::Report;
                } else {
                    ctx.request_repaint_after(REST_TIME - elapsed);
                }
            }
            ReaderPhase::Start | ReaderPhase::Report | ReaderPhase::Done => {}
        }
        None
    })
}

pub fn reader_awaiting_content(id: u64) -> bool {
    reader_on() && READER.with_borrow(|bench| {
        matches!(bench.phase, ReaderPhase::Reading)
            && bench.selected.is_some_and(|(selected, _)| id == selected)
    })
}

pub fn reader_content_error(id: u64, ctx: &eframe::egui::Context) {
    if reader_awaiting_content(id) {
        READER.with_borrow_mut(|bench| bench.selected = None);
        ctx.request_repaint();
    }
}

pub fn reader_present(ctx: &eframe::egui::Context, renderer: Option<&'static str>) {
    READER.with_borrow_mut(|bench| {
        if let Some((id, at)) = bench.selected.take() {
            if let Some(renderer) = renderer {
                if bench.restoring {
                    if bench.presented.last() == Some(&(id, renderer)) { bench.last_attempt = Some(id); }
                    ctx.request_repaint();
                    return;
                }
                bench.presented.push((id, renderer));
                bench.opens.push(at.elapsed().as_secs_f64() * 1000.0);
            }
            ctx.request_repaint();
        }
    });
}

pub fn reader_report(
    message: impl Fn(u64) -> Option<crate::model::Message>,
    reader: impl FnOnce() -> Option<crate::db::TextReader>,
    visible_ids: impl FnOnce() -> Vec<u64>,
) {
    let finished = READER.with_borrow_mut(|bench| {
        if !matches!(bench.phase, ReaderPhase::Report) {
            return None;
        }
        let finished = std::mem::take(bench);
        bench.phase = ReaderPhase::Done;
        Some(finished)
    });
    let Some(mut bench) = finished else { return };
    let messages: Option<Vec<_>> = bench.presented.iter().map(|&(id, _)| message(id)).collect();
    let text = reader();
    let visible_ids = visible_ids();
    std::thread::spawn(move || {
        // Read the benchmark copy after all samples, so hashing cannot warm the timed reads.
        let workload = messages.and_then(|messages| workload(&messages, &bench.presented, text.as_ref(), &visible_ids));
        if let Some(workload) = workload {
            bench.report(&workload);
        } else {
            crate::diag::log("bench reader: could not fingerprint the measured messages");
        }
    });
}

fn workload(
    messages: &[crate::model::Message],
    presented: &[(u64, &str)],
    reader: Option<&crate::db::TextReader>,
    visible_ids: &[u64],
) -> Option<String> {
    let mut hash = Sha256::new();
    let mut field = |bytes: &[u8]| {
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    };
    field(&(visible_ids.len() as u64).to_le_bytes());
    for id in visible_ids {
        field(&id.to_le_bytes());
    }
    for (m, &(id, renderer)) in messages.iter().zip(presented) {
        field(&id.to_le_bytes());
        field(renderer.as_bytes());
        field(m.subject.as_bytes());
        field(m.from_name.as_bytes());
        field(m.from_addr.as_bytes());
        field(m.to.as_bytes());
        field(m.cc.as_bytes());
        field(&(m.attachments.len() as u64).to_le_bytes());
        for (i, name) in m.attachments.iter().enumerate() {
            field(name.as_bytes());
            let metadata = m.attachment_files.get(i).and_then(|path| std::fs::metadata(path).ok());
            match metadata {
                Some(metadata) => field(&metadata.len().to_le_bytes()),
                None => field(&[]),
            }
        }
        if m.on_disk {
            field(reader?.text(id)?.as_bytes());
        } else {
            field(m.body.as_bytes());
        }
        if renderer != "plain" {
            field(&std::fs::read(&m.html_path).ok()?);
            if renderer == "blitz" {
                field(&(m.inline.len() as u64).to_le_bytes());
                for (cid, path) in &m.inline {
                    field(cid.as_bytes());
                    let url = url::Url::from_file_path(path).ok();
                    let bytes = url.as_ref().and_then(|url| crate::htmlview::read_file_resource(url, true));
                    field(&[u8::from(bytes.is_some())]);
                    field(bytes.as_deref().unwrap_or_default());
                }
            }
        }
        field(&[]);
    }
    Some(hash.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

pub fn reader_scroll_offset(max_offset: f32) -> Option<f32> {
    if !reader_on() {
        return None;
    }
    READER.with_borrow(|bench| {
        let ReaderPhase::Scrolling(start) = bench.phase else {
            return None;
        };
        let fraction = (start.elapsed().as_secs_f32() / SCROLL_TIME.as_secs_f32()).clamp(0.0, 1.0);
        Some(max_offset.clamp(0.0, 1000.0) * (1.0 - (2.0 * fraction - 1.0).abs()))
    })
}

pub fn reader_scroll_frame(frame: u64, offset: f32) {
    READER.with_borrow_mut(|bench| bench.scroll_frame(frame, offset, Instant::now()));
}

impl ReaderBench {
    fn scroll_frame(&mut self, frame: u64, offset: f32, now: Instant) {
        let ReaderPhase::Scrolling(start) = self.phase else { return };
        if self.last_scroll_frame.replace(frame) == Some(frame) {
            return;
        }
        let (min, max) = self.scroll_range.get_or_insert((offset, offset));
        *min = min.min(offset);
        *max = max.max(offset);
        self.record_scroll_interval(now);
        if now.duration_since(start) >= SCROLL_TIME {
            self.phase = ReaderPhase::Rest(now);
        }
    }

    fn record_scroll_interval(&mut self, now: Instant) {
        if let Some(previous) = self.last_frame.replace(now) {
            self.intervals.push(now.duration_since(previous).as_secs_f64() * 1000.0);
        }
    }

    fn report(&mut self, workload: &str) {
        let travel = self.scroll_range.map_or(0.0, |(min, max)| max - min);
        if self.intervals.len() < 2 || travel < 20.0 {
            crate::diag::log("bench reader: list did not scroll enough for a valid result");
            return;
        }
        self.opens.sort_by(f64::total_cmp);
        self.intervals.sort_by(f64::total_cmp);
        let [before, after, rest] = self.memory;
        if [before, after, rest].contains(&0) {
            crate::diag::log("bench reader: could not measure process memory");
            return;
        }
        // A 60 Hz frame has 16.67 ms available. Allow 1 ms scheduling jitter.
        let over_budget = self.intervals.iter().filter(|&&ms| ms > 1000.0 / 60.0 + 1.0).count();
        let interval_count = self.intervals.len();
        let result = serde_json::json!({
            "messages": self.opens.len(),
            "workload": workload,
            "renderer": self.renderer,
            "viewport": self.viewport,
            "open_ms": {
                "p50": percentile(&self.opens, 50),
                "p95": percentile(&self.opens, 95),
                "p99": percentile(&self.opens, 99),
            },
            "scroll_ms": {
                "p50": percentile(&self.intervals, 50),
                "p95": percentile(&self.intervals, 95),
                "p99": percentile(&self.intervals, 99),
            },
            "scroll_intervals": interval_count,
            "scroll_points": travel,
            "scroll_over_budget_percent": 100.0 * over_budget as f64 / interval_count as f64,
            "private_mb": { "before": before, "after": after, "rest": rest },
        });
        crate::diag::log(format!("bench reader v5 {result}"));
    }
}

/// Nearest-rank percentile. The caller passes a nonempty sorted slice.
fn percentile(sorted: &[f64], percent: usize) -> f64 {
    sorted[(sorted.len() * percent).div_ceil(100) - 1]
}

#[cfg(test)]
mod tests {
    #[test]
    fn scroll_samples_the_last_frame_at_the_same_point_as_earlier_frames() {
        use super::{ReaderBench, ReaderPhase, SCROLL_TIME};
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut bench = ReaderBench { phase: ReaderPhase::Scrolling(start), ..Default::default() };
        bench.scroll_frame(1, 150.0, start + SCROLL_TIME - Duration::from_millis(32));
        bench.scroll_frame(2, 100.0, start + SCROLL_TIME - Duration::from_millis(16));
        bench.scroll_frame(3, 0.0, start + SCROLL_TIME + Duration::from_millis(24));
        bench.scroll_frame(4, 0.0, start + SCROLL_TIME + Duration::from_millis(40));
        assert_eq!(bench.intervals, [16.0, 40.0]);
        assert!(matches!(bench.phase, ReaderPhase::Rest(_)));
    }

    #[test]
    fn reader_fingerprint_distinguishes_attachment_availability_and_size() {
        let directory = std::env::temp_dir().join(format!("poczta-bench-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("report.pdf");
        let mut message = crate::model::Message::blank();
        message.id = 42;
        message.attachments.push("report.pdf".into());
        message.attachment_files.push(path.to_string_lossy().into_owned());
        let checksum = |message: &crate::model::Message| {
            super::workload(std::slice::from_ref(message), &[(42, "plain")], None, &[42]).unwrap()
        };
        let missing = checksum(&message);
        std::fs::write(&path, "x").unwrap();
        let present = checksum(&message);
        std::fs::write(&path, "xxxx").unwrap();
        let larger = checksum(&message);
        assert_ne!(present, larger);
        message.attachments[0] = "longer-name.pdf".into();
        assert_ne!(larger, checksum(&message));
        std::fs::remove_dir_all(directory).unwrap();
        assert_ne!(missing, present);
    }

    #[test]
    fn blitz_fingerprint_distinguishes_allowed_and_blocked_inline_files() {
        let name = format!("bench-{:016x}.png", getrandom::u64().unwrap());
        let outside = std::env::temp_dir().join(&name);
        let inside = crate::model::cache_dir().join(name);
        let html = inside.with_extension("html");
        std::fs::write(&html, "<img src=\"cid:example\">").unwrap();
        std::fs::write(&inside, "same bytes").unwrap();
        std::fs::write(&outside, "same bytes").unwrap();
        let mut message = crate::model::Message::blank();
        message.id = 42;
        message.html_path = html.to_string_lossy().into_owned();
        message.inline.push(("example".into(), outside.to_string_lossy().into_owned()));
        let checksum = |message: &crate::model::Message| {
            super::workload(std::slice::from_ref(message), &[(42, "blitz")], None, &[42]).unwrap()
        };
        let blocked = checksum(&message);
        message.inline[0].1 = inside.to_string_lossy().into_owned();
        let allowed = checksum(&message);
        for file in [html, outside, inside] {
            std::fs::remove_file(file).unwrap();
        }
        assert_ne!(blocked, allowed);
    }

    #[test]
    fn reader_fingerprint_distinguishes_html_with_the_same_message_id() {
        let directory = std::env::temp_dir().join(format!("poczta-bench-{:016x}", getrandom::u64().unwrap()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("sample.html");
        let mut message = crate::model::Message::blank();
        message.id = 42;
        message.html_path = path.to_string_lossy().into_owned();
        let presented = [(42, "webview2")];
        std::fs::write(&path, "<p>before</p>").unwrap();
        let before = super::workload(std::slice::from_ref(&message), &presented, None, &[42]).unwrap();
        std::fs::write(&path, "<p>change</p>").unwrap();
        let after = super::workload(std::slice::from_ref(&message), &presented, None, &[42]).unwrap();
        std::fs::remove_dir_all(directory).unwrap();
        assert_ne!(before, after);
    }

    #[test]
    fn reader_restores_the_last_measured_message_after_a_timeout() {
        use super::*;
        let ctx = eframe::egui::Context::default();
        let scale = ctx.pixels_per_point();
        let size = ctx.viewport_rect().size() * scale;
        READER.with_borrow_mut(|bench| *bench = ReaderBench {
            phase: ReaderPhase::Reading,
            opens: vec![1.0, 2.0],
            presented: vec![(1, "plain"), (2, "plain")],
            last_attempt: Some(3),
            viewport: [size.x.round() as u32, size.y.round() as u32, scale.to_bits()],
            ..Default::default()
        });
        assert_eq!(reader_step(&ctx, None::<Vec<u64>>), Some(2));
        reader_present(&ctx, Some("plain"));
        READER.with_borrow_mut(|bench| {
            assert_eq!(bench.last_attempt, Some(2));
            assert_eq!(bench.opens.len(), 2);
            *bench = ReaderBench::default();
        });
    }

    #[test]
    fn reader_counts_the_interval_that_ends_scrolling() {
        use super::*;
        let ctx = eframe::egui::Context::default();
        let now = Instant::now();
        let scale = ctx.pixels_per_point();
        let size = ctx.viewport_rect().size() * scale;
        READER.with_borrow_mut(|bench| {
            *bench = ReaderBench {
                phase: ReaderPhase::Scrolling(now - SCROLL_TIME),
                last_frame: Some(now - std::time::Duration::from_secs(2)),
                viewport: [size.x.round() as u32, size.y.round() as u32, scale.to_bits()],
                ..Default::default()
            };
        });
        reader_step(&ctx, None::<Vec<u64>>);
        READER.with_borrow(|bench| assert!(matches!(bench.phase, ReaderPhase::Scrolling(_))));
        reader_scroll_frame(ctx.cumulative_frame_nr(), 120.0);
        READER.with_borrow_mut(|bench| {
            assert!(matches!(bench.phase, ReaderPhase::Rest(_)));
            assert_eq!(bench.intervals.len(), 1);
            assert!(bench.intervals[0] >= 2000.0);
            *bench = ReaderBench::default();
        });
    }

    #[test]
    fn nearest_rank_keeps_the_tail_in_small_samples() {
        assert_eq!(super::percentile(&[1.0, 2.0, 99.0], 50), 2.0);
        assert_eq!(super::percentile(&[1.0, 2.0, 99.0], 95), 99.0);
        assert_eq!(super::percentile(&[1.0, 2.0, 99.0], 99), 99.0);
    }
}
