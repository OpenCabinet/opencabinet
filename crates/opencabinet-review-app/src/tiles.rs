// SPDX-FileCopyrightText: 2026 OpenCabinet contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! The page, kept drawn in pieces at several zooms, as a map does.
//!
//! Drawing a page with hayro goes through all of its content, so it is
//! done as seldom as possible:
//!
//! - Pieces of 256 × 256 pixels are kept for every zoom they were drawn
//!   at, up to [`BUDGET`] bytes: going back to a zoom seen before draws
//!   nothing.
//! - While the zoom changes, nothing new is drawn: the window stretches the
//!   pieces it has, which costs almost nothing. Once the zoom has rested
//!   for [`SETTLE`], the pieces missing at that zoom are drawn.
//! - A light picture of the whole page, the overview, lies under the
//!   pieces, so no part of the page shows empty. The pages before and
//!   after get theirs too, when there is nothing else to draw.
//! - Drawing is done on threads of their own; work no longer wanted, as
//!   when the zoom has changed again, is skipped.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, mpsc};
use std::time::{Duration, Instant};

use opencabinet_pdf::{Bitmap, Document, Error, Point, Renderer, View};
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

use crate::probe;

/// Jobs sent to the drawing threads and not done yet, in every window.
static DRAWING: AtomicUsize = AtomicUsize::new(0);

/// Whether pieces of a page in view are being drawn, so that other work
/// on pictures, such as thumbnails, can wait for them.
#[must_use]
pub fn drawing() -> bool {
    DRAWING.load(Ordering::Relaxed) > 0
}

/// The side of a piece, in pixels.
pub const TILE: u32 = 256;
/// Zoom steps in a doubling: zooms closer than this are drawn as one.
const STEPS: f64 = 1024.0;
/// The most bytes of pieces kept: 192 MB, a twentieth of a machine with
/// 4 GB (ADR-0014).
const BUDGET: usize = 192 << 20;
/// The longer side of a page's overview, in pixels.
const OVERVIEW_SIDE: f64 = 1280.0;
/// The most jobs a thread draws with what it learned of a PDF before it
/// starts anew, so that what it keeps of the letters drawn stays small.
const RUN: usize = 256;
/// How long the zoom rests before the pieces at it are drawn.
pub const SETTLE: Duration = Duration::from_millis(120);
/// How long the view rests before the pages before and after are
/// drawn, small.
const IDLE: Duration = Duration::from_secs(1);

/// A page of a drawing as seen: which drawing, which version of it, which
/// page and how turned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct PageKey {
    pub generation: usize,
    pub version: u64,
    pub page: usize,
    pub turn: u8,
}

/// A piece: of which page, at which zoom level, and where.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileId {
    pub page: PageKey,
    pub level: i32,
    pub column: i64,
    pub row: i64,
}

/// The level of `zoom`, pixels per point.
#[must_use]
#[expect(clippy::cast_possible_truncation, reason = "zooms are small")]
pub fn level_of(zoom: f64) -> i32 {
    (zoom.log2() * STEPS).round() as i32
}

/// The zoom of `level`.
#[must_use]
pub fn zoom_of(level: i32) -> f64 {
    (f64::from(level) / STEPS).exp2()
}

/// A picture laid on the page: where, in points of the page as seen.
#[derive(Clone)]
pub struct Placed {
    pub id: TileId,
    pub image: Image,
    /// Left, top, right and bottom.
    pub rect: [f64; 4],
}

/// What shows of the page, bottom to top.
#[derive(Default)]
pub struct Layers {
    pub overview: Vec<Placed>,
    /// Pieces of another zoom, stretched, where those of this zoom are not
    /// drawn yet.
    pub under: Vec<Placed>,
    /// Pieces of this zoom.
    pub over: Vec<Placed>,
    /// Whether the page shows sharp: every piece of this zoom drawn.
    pub sharp: bool,
}

struct Kept {
    image: Image,
    rect: [f64; 4],
    used: u64,
}

/// How much a job is wanted once the view has moved on.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Want {
    /// Its pieces still in view or around it.
    InView,
    /// Always: the overview of the page shown.
    Keep,
    /// While the same drawing shows: the overviews of other pages.
    Prefetch,
}

/// Pieces at a zoom, by column and row, to be drawn in one pass.
struct Job {
    want: Want,
    key: PageKey,
    level: i32,
    document: Document,
    view: View,
    pieces: Vec<(i64, i64)>,
}

/// Pieces drawn, by column and row.
type Drawn = Vec<((i64, i64), Bitmap)>;

struct Done {
    key: PageKey,
    level: i32,
    zoom: f64,
    asked: Vec<(i64, i64)>,
    drawn: Drawn,
    /// Why the page could not be drawn, if it could not.
    failed: Option<Error>,
}

type Queue = Arc<(Mutex<(VecDeque<Job>, bool)>, Condvar)>;

/// What is in view, for the threads to skip pieces no longer wanted.
#[derive(Clone, Copy, Default)]
struct Focus {
    key: Option<PageKey>,
    level: i32,
    /// First and last column and row in view, and one more around.
    area: [i64; 4],
}

impl Focus {
    fn wants(&self, key: PageKey, level: i32, (column, row): (i64, i64)) -> bool {
        self.key == Some(key)
            && self.level == level
            && (self.area[0]..=self.area[2]).contains(&column)
            && (self.area[1]..=self.area[3]).contains(&row)
    }
}

/// Threads that draw, taking jobs from a queue.
struct Pool {
    queue: Queue,
    /// What is in view now.
    focus: Arc<Mutex<Focus>>,
    done: mpsc::Receiver<Done>,
}

impl Pool {
    fn new() -> Self {
        // One core stays with the window.
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get().saturating_sub(1))
            .clamp(1, 3);
        let queue: Queue = Arc::new((Mutex::new((VecDeque::new(), false)), Condvar::new()));
        let focus = Arc::new(Mutex::new(Focus::default()));
        let (outbox, done) = mpsc::channel();
        for _ in 0..workers {
            let queue = Arc::clone(&queue);
            let focus = Arc::clone(&focus);
            let outbox = outbox.clone();
            std::thread::spawn(move || {
                // Jobs of one document, one after another, share what
                // was learned of its PDF; another document starts anew,
                // and so does a long run, so what is kept stays small.
                let mut job = next(&queue);
                while let Some(first) = job.take() {
                    let document = first.document.clone();
                    let mut carried = Some(first);
                    let read = opencabinet_pdf::with_renderer(&document, |renderer| {
                        let mut run = 0;
                        while let Some(job) = carried.take() {
                            run += 1;
                            if !job.document.is_same(&document) || run > RUN {
                                return Some(job);
                            }
                            if outbox.send(work(job, &focus, renderer)).is_err() {
                                return None;
                            }
                            carried = next(&queue);
                        }
                        None
                    });
                    job = if let Ok(next_job) = read {
                        next_job
                    } else {
                        // Unreadable: its job comes back with nothing.
                        if let Some(job) = carried.take()
                            && outbox.send(nothing(job)).is_err()
                        {
                            break;
                        }
                        next(&queue)
                    };
                }
            });
        }
        Self { queue, focus, done }
    }

    fn send(&self, job: Job, first: bool) {
        let (lock, ready) = &*self.queue;
        if let Ok(mut queue) = lock.lock() {
            DRAWING.fetch_add(1, Ordering::Relaxed);
            if first {
                queue.0.push_front(job);
            } else {
                queue.0.push_back(job);
            }
            ready.notify_one();
        }
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        let (lock, ready) = &*self.queue;
        if let Ok(mut queue) = lock.lock() {
            DRAWING.fetch_sub(queue.0.len(), Ordering::Relaxed);
            queue.0.clear();
            queue.1 = true;
        }
        ready.notify_all();
    }
}

/// The next job, waiting for one; none once the pool is gone.
fn next(queue: &Queue) -> Option<Job> {
    let (lock, ready) = &**queue;
    let mut queue = lock.lock().ok()?;
    loop {
        if queue.1 {
            return None;
        }
        if let Some(job) = queue.0.pop_front() {
            return Some(job);
        }
        queue = ready.wait(queue).ok()?;
    }
}

/// A job given up: nothing drawn.
fn nothing(job: Job) -> Done {
    DRAWING.fetch_sub(1, Ordering::Relaxed);
    Done {
        key: job.key,
        level: job.level,
        zoom: job.view.zoom,
        drawn: Vec::new(),
        asked: job.pieces,
        failed: Some(Error::Invalid),
    }
}

/// Does what of `job` is still wanted.
fn work(job: Job, focus: &Mutex<Focus>, renderer: &mut Renderer<'_>) -> Done {
    let focus = focus.lock().map(|f| *f).unwrap_or_default();
    let wanted: Vec<(i64, i64)> = match job.want {
        Want::Keep => job.pieces.clone(),
        Want::Prefetch => {
            let same = focus.key.is_some_and(|k| {
                k.generation == job.key.generation && k.version == job.key.version
            });
            if same { job.pieces.clone() } else { Vec::new() }
        }
        Want::InView => job
            .pieces
            .iter()
            .copied()
            .filter(|&at| focus.wants(job.key, job.level, at))
            .collect(),
    };
    let (drawn, failed) = match draw_pieces(job.view, &wanted, |v| renderer.render_clear(v)) {
        Ok(drawn) => (drawn, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    DRAWING.fetch_sub(1, Ordering::Relaxed);
    Done {
        key: job.key,
        level: job.level,
        zoom: job.view.zoom,
        drawn,
        asked: job.pieces,
        failed,
    }
}

/// The `pieces` (columns and rows) of `view`'s zoom, drawn in one pass,
/// since drawing goes through the whole page however little is drawn;
/// then cut.
fn draw_pieces(
    view: View,
    pieces: &[(i64, i64)],
    draw: impl FnOnce(View) -> Result<Bitmap, Error>,
) -> Result<Drawn, Error> {
    let Some(&first) = pieces.first() else {
        return Ok(Vec::new());
    };
    let (c0, r0) = pieces
        .iter()
        .fold(first, |(c, r), p| (c.min(p.0), r.min(p.1)));
    let (c1, r1) = pieces
        .iter()
        .fold(first, |(c, r), p| (c.max(p.0), r.max(p.1)));
    let (across, down) = (
        u32::try_from(c1 - c0 + 1).unwrap_or(1),
        u32::try_from(r1 - r0 + 1).unwrap_or(1),
    );
    let side = f64::from(TILE);
    probe::count(TILE * across, TILE * down);
    #[expect(clippy::cast_precision_loss, reason = "tile numbers")]
    let whole = draw(View {
        origin: Point::new(c0 as f64 * side, r0 as f64 * side),
        width: TILE * across,
        height: TILE * down,
        ..view
    })?;
    let stride = (TILE * across) as usize * 4;
    let row = TILE as usize * 4;
    Ok(pieces
        .iter()
        .map(|&at| {
            let (left, top) = (
                usize::try_from(at.0 - c0).unwrap_or(0) * row,
                usize::try_from(at.1 - r0).unwrap_or(0) * TILE as usize,
            );
            let mut pixels = Vec::with_capacity(row * TILE as usize);
            for y in top..top + TILE as usize {
                let from = y * stride + left;
                pixels.extend_from_slice(&whole.pixels[from..from + row]);
            }
            (
                at,
                Bitmap {
                    width: TILE,
                    height: TILE,
                    pixels,
                },
            )
        })
        .collect())
}

/// The columns and rows of the pieces at `zoom` that cover `rect` (points
/// of the page as seen), and `around` more on every side, kept on a page
/// `size` points large.
#[expect(clippy::cast_possible_truncation, reason = "tile numbers")]
fn pieces_in(rect: [f64; 4], zoom: f64, size: (f64, f64), around: i64) -> Vec<(i64, i64)> {
    let piece = f64::from(TILE) / zoom;
    let range = |from: f64, to: f64, length: f64| {
        let last_on_page = (length / piece).ceil() as i64 - 1;
        let first = ((from / piece).floor() as i64 - around).max(0);
        let last = (((to / piece).ceil() as i64) - 1 + around).min(last_on_page);
        first..=last
    };
    let columns = range(rect[0], rect[2], size.0);
    let rows = range(rect[1], rect[3], size.1);
    rows.flat_map(|r| columns.clone().map(move |c| (c, r)))
        .collect()
}

/// Where piece `at` lies, at `zoom`, in points.
#[expect(clippy::cast_precision_loss, reason = "tile numbers")]
fn rect_of(at: (i64, i64), zoom: f64) -> [f64; 4] {
    let side = f64::from(TILE) / zoom;
    [
        at.0 as f64 * side,
        at.1 as f64 * side,
        (at.0 + 1) as f64 * side,
        (at.1 + 1) as f64 * side,
    ]
}

fn overlaps(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3]
}

/// The image the window shows for `bitmap`.
fn image(bitmap: &Bitmap) -> Image {
    Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
        &bitmap.pixels,
        bitmap.width,
        bitmap.height,
    ))
}

/// The pieces kept, and those being drawn.
pub struct Tiles {
    kept: HashMap<TileId, Kept>,
    clock: u64,
    asked: HashSet<TileId>,
    pool: Option<Pool>,
    /// The view shown last, since when, and whether the pages before and
    /// after were asked for since.
    last_view: Option<View>,
    moved: Instant,
    prefetched: bool,
    /// The page and level shown, and since when.
    target: Option<(PageKey, i32)>,
    since: Instant,
    /// Jobs sent and not back yet.
    pending: usize,
    /// Which pages show pictures.
    pictures: HashMap<PageKey, bool>,
    /// Pages that could not be drawn, and why.
    failed: HashMap<PageKey, Error>,
}

impl Default for Tiles {
    fn default() -> Self {
        Self {
            kept: HashMap::new(),
            clock: 0,
            asked: HashSet::new(),
            pool: None,
            target: None,
            since: Instant::now(),
            last_view: None,
            moved: Instant::now(),
            prefetched: false,
            pending: 0,
            pictures: HashMap::new(),
            failed: HashMap::new(),
        }
    }
}

impl Tiles {
    /// Takes in what was drawn apart; whether anything came.
    pub fn take_drawn(&mut self) -> bool {
        let Some(pool) = &self.pool else {
            return false;
        };
        let mut came = Vec::new();
        while let Ok(done) = pool.done.try_recv() {
            came.push(done);
        }
        let any = !came.is_empty();
        for done in came {
            self.pending = self.pending.saturating_sub(1);
            for &at in &done.asked {
                self.asked.remove(&id(done.key, done.level, at));
            }
            // Only of the drawing and version shown.
            let current = self.target.is_some_and(|(k, _)| {
                k.generation == done.key.generation && k.version == done.key.version
            });
            if !current {
                continue;
            }
            if let Some(e) = done.failed {
                // Not asked again: it would fail again.
                self.failed.insert(done.key, e);
            }
            for (at, bitmap) in done.drawn {
                self.kept.insert(
                    id(done.key, done.level, at),
                    Kept {
                        image: image(&bitmap),
                        rect: rect_of(at, done.zoom),
                        used: self.clock,
                    },
                );
            }
        }
        any
    }

    /// Why the page shown could not be drawn, if it could not.
    #[must_use]
    pub fn failed(&self) -> Option<&Error> {
        self.target.and_then(|(key, _)| self.failed.get(&key))
    }

    /// Whether drawing is under way.
    #[must_use]
    pub fn waiting(&self) -> bool {
        self.pending > 0
    }

    /// Whether the view is still settling, so the window should look again
    /// shortly: the zoom for the pieces at it to be drawn, the view for the
    /// pages before and after.
    #[must_use]
    pub fn settling(&self) -> bool {
        self.target.is_some()
            && (self.since.elapsed() < SETTLE || (self.moved.elapsed() < IDLE && !self.prefetched))
    }

    fn send(&mut self, job: Job, first: bool) {
        let pool = self.pool.get_or_insert_with(Pool::new);
        for &at in &job.pieces {
            self.asked.insert(id(job.key, job.level, at));
        }
        pool.send(job, first);
        self.pending += 1;
    }

    /// Asks for `pieces` at `level`, row by row: drawing costs about as
    /// much as the pixels drawn, so small jobs cost little more, and the
    /// threads skip sooner what has gone out of view. A page with pictures
    /// goes in one job: each pass decodes its pictures whole, and a
    /// scanned sheet takes longer to decode than to draw.
    fn ask(
        &mut self,
        document: &Document,
        key: PageKey,
        level: i32,
        pieces: Vec<(i64, i64)>,
        want: Want,
        first: bool,
    ) {
        if self.failed.contains_key(&key) {
            return;
        }
        let pieces: Vec<(i64, i64)> = pieces
            .into_iter()
            .filter(|&at| {
                let id = id(key, level, at);
                !self.kept.contains_key(&id) && !self.asked.contains(&id)
            })
            .collect();
        let mut rows: Vec<i64> = pieces.iter().map(|p| p.1).collect();
        rows.sort_unstable();
        rows.dedup();
        // Pushed to the front in reverse, so the first row is done first.
        if first {
            rows.reverse();
        }
        let view = View {
            page: key.page,
            zoom: zoom_of(level),
            origin: Point::new(0.0, 0.0),
            width: TILE,
            height: TILE,
            turn: key.turn,
        };
        let jobs: Vec<Vec<(i64, i64)>> = if self.shows_pictures(document, key) {
            vec![pieces]
        } else {
            rows.into_iter()
                .map(|row| pieces.iter().copied().filter(|p| p.1 == row).collect())
                .collect()
        };
        for pieces in jobs.into_iter().filter(|p| !p.is_empty()) {
            self.send(
                Job {
                    want,
                    key,
                    level,
                    document: document.clone(),
                    view,
                    pieces,
                },
                first,
            );
        }
    }

    /// Whether `key`'s page shows pictures, looked at once per page.
    fn shows_pictures(&mut self, document: &Document, key: PageKey) -> bool {
        *self
            .pictures
            .entry(key)
            .or_insert_with(|| opencabinet_pdf::shows_pictures(document, key.page))
    }

    /// Asks for the overview of `key`'s page: the whole page, small, in
    /// pieces, after everything else.
    fn ask_overview(&mut self, document: &Document, key: PageKey, want: Want) {
        let Some(level) = overview_level(document, key) else {
            return;
        };
        let page = document.pages()[key.page].turned(key.turn);
        let size = (page.width, page.height);
        let all = pieces_in([0.0, 0.0, size.0, size.1], zoom_of(level), size, 0);
        self.ask(document, key, level, all, want, false);
    }

    /// What shows of `view` of `document`, whose page as seen is `size`
    /// points large; `which` says which drawing and version it is.
    /// Nothing waits for drawing: what is not drawn yet is asked for.
    #[expect(clippy::too_many_lines, reason = "one view, step by step")]
    pub fn layers(
        &mut self,
        document: &Document,
        view: View,
        size: (f64, f64),
        (generation, version): (usize, u64),
    ) -> Layers {
        let key = PageKey {
            generation,
            version,
            page: view.page,
            turn: view.turn,
        };
        let level = level_of(view.zoom);
        let zoom = zoom_of(level);
        if self.target != Some((key, level)) {
            if self.target.is_none_or(|(k, _)| k != key) {
                // Another page, drawing or version: what is not of this
                // drawing and version is of no more use.
                self.kept
                    .retain(|id, _| id.page.generation == generation && id.page.version == version);
                self.pictures
                    .retain(|k, _| k.generation == generation && k.version == version);
                self.failed
                    .retain(|k, _| k.generation == generation && k.version == version);
            }
            self.target = Some((key, level));
            self.since = Instant::now();
        }
        if self.last_view != Some(view) {
            self.last_view = Some(view);
            self.moved = Instant::now();
            self.prefetched = false;
        }
        self.clock += 1;
        self.take_drawn();
        let seen = [
            view.origin.x / view.zoom,
            view.origin.y / view.zoom,
            (view.origin.x + f64::from(view.width)) / view.zoom,
            (view.origin.y + f64::from(view.height)) / view.zoom,
        ];
        let wanted = pieces_in(seen, zoom, size, 0);
        if let Ok(mut focus) = self.pool.get_or_insert_with(Pool::new).focus.lock() {
            let around = pieces_in(seen, zoom, size, 1);
            let ends = |f: fn(&(i64, i64)) -> i64| {
                (
                    around.iter().map(f).min().unwrap_or(0),
                    around.iter().map(f).max().unwrap_or(-1),
                )
            };
            let (columns, rows) = (ends(|p| p.0), ends(|p| p.1));
            *focus = Focus {
                key: Some(key),
                level,
                area: [columns.0, rows.0, columns.1, rows.1],
            };
        }
        if !self.kept.keys().any(|id| id.page == key) {
            // The first view of a page: drawn first of all, away from
            // the window, which shows the paper meanwhile and answers the
            // mouse instead of waiting.
            self.ask(document, key, level, wanted.clone(), Want::InView, true);
        }
        if self.since.elapsed() >= SETTLE {
            self.ask(document, key, level, wanted.clone(), Want::InView, true);
        }
        // The page's overview, after what is in view.
        self.ask_overview(document, key, Want::Keep);
        if self.since.elapsed() >= SETTLE && self.pending == 0 {
            // Then a ring around the view, so moving finds it drawn.
            let ring: Vec<(i64, i64)> = pieces_in(seen, zoom, size, 1)
                .into_iter()
                .filter(|at| !wanted.contains(at))
                .collect();
            self.ask(document, key, level, ring, Want::InView, false);
        }
        if self.moved.elapsed() >= IDLE && self.pending == 0 && !self.prefetched {
            // Resting: the pages before and after, small.
            self.prefetched = true;
            for page in [view.page + 1, view.page.wrapping_sub(1)] {
                if page < document.pages().len() {
                    self.ask_overview(document, PageKey { page, ..key }, Want::Prefetch);
                }
            }
        }
        let mut layers = Layers::default();
        let clock = self.clock;
        let place = |id: TileId, kept: &mut Kept| {
            kept.used = clock;
            Placed {
                id,
                image: kept.image.clone(),
                rect: kept.rect,
            }
        };
        for &at in &wanted {
            let id = id(key, level, at);
            if let Some(kept) = self.kept.get_mut(&id) {
                layers.over.push(place(id, kept));
            }
        }
        layers.sharp = layers.over.len() == wanted.len();
        let overview = overview_level(document, key).filter(|&l| l != level);
        if let Some(overview) = overview {
            for (id, kept) in &mut self.kept {
                if id.page == key && id.level == overview {
                    layers.overview.push(place(*id, kept));
                }
            }
        }
        if !layers.sharp {
            // The level nearest this one with pieces in view, finer ones
            // first, stretched under where pieces are missing.
            let nearest = self
                .kept
                .iter()
                .filter(|(id, kept)| {
                    id.page == key
                        && id.level != level
                        && Some(id.level) != overview
                        && overlaps(kept.rect, seen)
                })
                .map(|(id, _)| id.level)
                .min_by_key(|&l| {
                    let off = i64::from(l) - i64::from(level);
                    // A finer picture shrunk looks better than a coarser
                    // one stretched.
                    if off > 0 { off } else { -off * 2 }
                });
            if let Some(nearest) = nearest {
                let mut under: Vec<Placed> = Vec::new();
                for (id, kept) in &mut self.kept {
                    if id.page == key && id.level == nearest && overlaps(kept.rect, seen) {
                        under.push(place(*id, kept));
                    }
                }
                layers.under = under;
            }
        }
        self.forget();
        layers
    }

    /// Lets go of the pieces used least, beyond what is kept; never of
    /// those just shown.
    fn forget(&mut self) {
        let most = BUDGET / (TILE * TILE * 4) as usize;
        if self.kept.len() <= most {
            return;
        }
        let mut old: Vec<(u64, TileId)> = self
            .kept
            .iter()
            .filter(|(_, k)| k.used != self.clock)
            .map(|(id, k)| (k.used, *id))
            .collect();
        old.sort_unstable_by_key(|(used, _)| *used);
        let extra = self.kept.len() - most;
        for (_, id) in old.into_iter().take(extra) {
            self.kept.remove(&id);
        }
    }
}

/// The level of `key`'s page's overview.
fn overview_level(document: &Document, key: PageKey) -> Option<i32> {
    let page = document.pages().get(key.page)?.turned(key.turn);
    Some(level_of(
        OVERVIEW_SIDE / page.width.max(page.height).max(1.0),
    ))
}

fn id(page: PageKey, level: i32, (column, row): (i64, i64)) -> TileId {
    TileId {
        page,
        level,
        column,
        row,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sheet() -> Document {
        Document::open(opencabinet_pdf::sample::sheets(2, 2592.0, 1728.0, 40)).unwrap()
    }

    fn view(zoom: f64, x: f64, y: f64) -> View {
        View {
            page: 0,
            zoom,
            origin: Point::new(x, y),
            width: 800,
            height: 600,
            turn: 0,
        }
    }

    /// Waits until nothing is being drawn.
    fn rest(tiles: &mut Tiles, document: &Document, view: View) -> Layers {
        let start = Instant::now();
        loop {
            std::thread::sleep(Duration::from_millis(5));
            tiles.take_drawn();
            let layers = tiles.layers(document, view, (2592.0, 1728.0), (0, 0));
            if (layers.sharp && !tiles.waiting() && !tiles.settling())
                || start.elapsed().as_secs() > 20
            {
                return layers;
            }
        }
    }

    #[test]
    fn zooms_close_together_share_a_level() {
        assert_eq!(level_of(1.0), 0);
        assert_eq!(level_of(2.0), 1024);
        assert_eq!(level_of(1.0001), 0);
        assert!((zoom_of(level_of(0.37)) / 0.37 - 1.0).abs() < 1e-3);
    }

    #[test]
    fn pieces_stay_on_the_page() {
        // A view larger than the page, from left of and above it.
        let pieces = pieces_in([-100.0, -100.0, 5000.0, 5000.0], 0.25, (2592.0, 1728.0), 1);
        let columns = pieces.iter().map(|p| p.0).max().unwrap() + 1;
        let rows = pieces.iter().map(|p| p.1).max().unwrap() + 1;
        // 2592 × 0.25 = 648 px: 3 columns; 1728 × 0.25 = 432 px: 2 rows.
        assert_eq!((columns, rows), (3, 2));
        assert!(pieces.iter().all(|p| p.0 >= 0 && p.1 >= 0));
    }

    #[test]
    fn the_first_view_waits_for_nothing_and_a_zoom_seen_before_draws_nothing() {
        let document = sheet();
        let mut tiles = Tiles::default();
        let near = view(1.0, 400.0, 300.0);
        // The first view of a page is asked for, first of all, and the
        // window does not wait for it.
        let first = tiles.layers(&document, near, (2592.0, 1728.0), (0, 0));
        assert!(!first.sharp && first.over.is_empty());
        assert!(tiles.waiting());
        assert!(rest(&mut tiles, &document, near).sharp);
        // Zooming out: the pieces of before stand in, stretched, and the
        // overview lies under them; nothing at the new zoom yet.
        let far = view(0.5, 200.0, 150.0);
        let moving = tiles.layers(&document, far, (2592.0, 1728.0), (0, 0));
        assert!(!moving.sharp);
        assert!(!moving.under.is_empty());
        assert!(!moving.overview.is_empty());
        let rested = rest(&mut tiles, &document, far);
        assert!(rested.sharp);
        // Back to the zoom of before: all there at once, while the zoom
        // is still settling and nothing is drawn.
        let back = tiles.layers(&document, near, (2592.0, 1728.0), (0, 0));
        assert!(tiles.settling());
        assert!(back.sharp);
        assert!(back.under.is_empty());
    }

    #[test]
    fn a_scanned_page_is_drawn_in_one_pass() {
        let document = Document::open(opencabinet_pdf::sample::scanned(2592.0, 1728.0)).unwrap();
        let mut tiles = Tiles::default();
        let near = view(1.0, 400.0, 300.0);
        tiles.layers(&document, near, (2592.0, 1728.0), (0, 0));
        // Pieces around the view, over several rows: one job, not one a
        // row, since each pass decodes the whole picture.
        let around = pieces_in([300.0, 200.0, 1300.0, 1000.0], 1.0, (2592.0, 1728.0), 0);
        let before = tiles.pending;
        let key = tiles.target.unwrap().0;
        tiles.ask(&document, key, 0, around, Want::InView, false);
        assert_eq!(tiles.pending - before, 1);
        let rested = rest(&mut tiles, &document, near);
        assert!(rested.sharp);
    }

    #[test]
    fn a_page_that_cannot_be_drawn_is_not_asked_for_again() {
        let document = sheet();
        let mut tiles = Tiles::default();
        tiles.layers(&document, view(1.0, 0.0, 0.0), (2592.0, 1728.0), (0, 0));
        // As a drawing thread reports for a page it cannot draw.
        tiles.failed.insert(tiles.target.unwrap().0, Error::Invalid);
        let before = tiles.pending;
        tiles.layers(&document, view(2.0, 0.0, 0.0), (2592.0, 1728.0), (0, 0));
        assert_eq!(tiles.pending, before, "nothing more asked");
        assert!(tiles.failed().is_some());
    }

    #[test]
    fn another_version_forgets_the_pieces_of_the_last() {
        let document = sheet();
        let mut tiles = Tiles::default();
        let near = view(1.0, 0.0, 0.0);
        rest(&mut tiles, &document, near);
        let layers = tiles.layers(&document, near, (2592.0, 1728.0), (0, 1));
        assert!(layers.over.iter().all(|p| p.id.page.version == 1));
        assert!(tiles.kept.keys().all(|id| id.page.version == 1));
    }
}
