//! Synced lyrics: the inspector drawer and full-screen Now Playing.
//!
//! Lines are laid out from measured wrapped heights so the active line rests at a steady anchor.
//! Lines that are being sung are drawn word by word, so each word can light up and rise on its own;
//! the others are memoized. Backing vocals sit in smaller type under the line they answer, and
//! only while it is sung: the lines below make room for them.

use std::cell::{Cell, RefCell};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;

use lyra_core::{LyricLine, LyricWord, Lyrics};
use rune::text::Span;
use rune::{Beat, Color, El, Live, LoopSpec, Sequence, col, el, memo, row, text};
use unicode_segmentation::UnicodeSegmentation;

use crate::app::Lyra;
use crate::app::lyrics::Rest;
use crate::icons;
use crate::theme::{self, Theme};
use crate::ui::kit::{self, ChildOpt};

pub const DRAWER_PAD_X: f32 = 20.0;
pub const DRAWER_PAD_Y: f32 = 16.0;
const DRAWER_DOT: f32 = 6.0;
pub const DRAWER_ANCHOR: f32 = 96.0;

const BIG_DOT: f32 = 11.0;
const BIG_ANCHOR: f32 = 0.42;
/// How large the other lines are beside the sung one in full screen, as in Cider.
const BIG_REST: f32 = 0.76;
/// Room for letters that glow or blur past the edges of the column.
const BLEED: f32 = 24.0;
/// The space between two lines of a song, in ems. It is the same however often they wrap.
const GAP: f32 = 0.78;
/// How soft the lines one, two, three and more away from the sung one are, in ems, as on the
/// iPhone, and how strongly they show.
const BLUR: [f32; 4] = [0.06, 0.09, 0.105, 0.12];
const REST_INK: f32 = 0.36;
/// The MiniPlayer's lyrics are narrower than this at any width it can have.
const MINI_W: f32 = 520.0;
const FEATHER: f32 = 1.8;
/// A sung word rises over at least this long and stays up until its line leaves.
const RISE_MS: f64 = 700.0;
/// A word held at least this long swells and glows letter by letter.
const HELD_MS: f64 = 1_000.0;
const GLOW_FADE_MS: f64 = 600.0;
/// Backing vocals, relative to the line above them: their type, the space over them, and how
/// strongly they light up.
const BACKING: f32 = 0.64;
const BACKING_GAP: f32 = 0.3;
const BACKING_INK: f32 = 0.5;
pub const HOLD_SECS: f64 = 5.0;
pub const FS_SCROLL: &str = "fs-lyric-scroll";
pub const GAP_MS: u64 = 5_000;

/// A lyric line as it is drawn: the lead voice and, under it, the backing one.
struct Voices {
    lead: LyricLine,
    backing: Option<LyricLine>,
    timed: bool,
}

#[derive(Clone)]
struct LyricsMeta {
    fp: u64,
    voices: Arc<[Voices]>,
    ends_right: Option<Arc<[bool]>>,
}

#[derive(Clone)]
struct ColumnMemo {
    key: u64,
    column: Column,
}

/// Where the lines are when none of them is sung.
#[derive(Clone)]
struct Column {
    heights: Arc<[f32]>,
    tops: Arc<[f32]>,
    /// The room each line takes under it while it is sung: it grows, and shows its backing vocals.
    rooms: Arc<[f32]>,
}

/// A word, or one letter of a held word, placed in its line.
struct Piece {
    a: usize,
    b: usize,
    x: f32,
    y: f32,
    w: f32,
    start: f64,
    word: Rc<Word>,
    pose: Pose,
}

/// Where a piece has got to. It is bound, so singing never builds the view again.
struct Pose {
    lift: Live<[f32; 2]>,
    /// The part of its box that is lit, in points.
    lit: Live<[f32; 4]>,
    swell: Live<f32>,
    halo: Live<f32>,
}

impl Pose {
    fn new() -> Self {
        Self {
            lift: Live::new([0.0; 2]),
            lit: Live::new([0.0; 4]),
            swell: Live::new(1.0),
            halo: Live::new(0.0),
        }
    }
}

/// A voice that is being sung on screen. `pieces` is `None` when its line is drawn whole.
struct Sung {
    line_idx: usize,
    pieces: Option<Rc<[Piece]>>,
    style: rune::TextStyle,
}

/// A line of the column, or the dots before it. One that changes its look on the way to its
/// place is drawn once in each look, one layer over another.
struct Carried {
    line_idx: usize,
    place: Live<[f32; 2]>,
    scale: Live<f32>,
    /// Its look for each place the column has rested on, and the layer that has it.
    looks: Vec<(Look, usize)>,
    layers: Vec<Layer>,
}

impl Carried {
    fn new(line_idx: usize) -> Self {
        Self {
            line_idx,
            place: Live::new([0.0; 2]),
            scale: Live::new(1.0),
            looks: Vec::new(),
            layers: Vec::new(),
        }
    }
}

struct Layer {
    /// How opaque its ink is, where it is weakest.
    ink: f32,
    shows: Live<f32>,
}

/// What moves in the lyrics on screen.
#[derive(Default)]
struct Stage {
    /// How far each move in flight takes the column.
    steps: Vec<f32>,
    rooms: Arc<[f32]>,
    lines: Vec<Carried>,
    sung: Vec<Sung>,
}

/// The time and place of a whole word: its syllables as (start, end, left, right).
struct Word {
    x: f32,
    w: f32,
    syllables: Vec<(f64, f64, f32, f32)>,
}

#[derive(Clone)]
struct Placed {
    key: u64,
    pieces: Option<Rc<[Piece]>>,
}

thread_local! {
    static META_MEMO: RefCell<[Option<LyricsMeta>; 2]> = const { RefCell::new([None, None]) };
    static COLUMN_MEMO: RefCell<[Option<ColumnMemo>; 2]> = const { RefCell::new([None, None]) };
    /// Room for the lines that can be moving at once, with their backing vocals.
    static PLACED_MEMO: RefCell<[Option<Placed>; 16]> = const { RefCell::new([const { None }; 16]) };
    static STAGE: RefCell<Stage> = RefCell::default();
}

/// How much each place the column has rested on still counts for line `i`, oldest first.
fn shares(s: &Lyra, i: usize) -> Vec<f32> {
    let mut shares = vec![1.0];
    for m in &s.lyric_moves {
        let left = m.left(i, s.clock);
        shares.iter_mut().for_each(|share| *share *= left);
        shares.push(1.0 - left);
    }
    shares
}

/// The places the column has rested on, in the order of [`shares`].
fn rests(s: &Lyra) -> impl Iterator<Item = Option<Rest>> {
    let first = s.lyric_moves.first().map_or(s.lyric_rest, |m| Some(m.from));
    std::iter::once(first).chain(s.lyric_moves.iter().map(|m| Some(m.to)))
}

/// How far line `i` is from its place in the column: on its way there, or down to make room for
/// the sung lines above it.
fn offset(s: &Lyra, i: usize, steps: &[f32], rooms: &[f32]) -> f32 {
    let room = |rest: Option<Rest>| -> f32 {
        let sung = rest.into_iter().flat_map(Rest::lines);
        sung.filter(|l| *l < i).map(|l| rooms[l]).sum()
    };
    let rooms = rests(s).zip(shares(s, i)).map(|(r, share)| room(r) * share);
    s.lyric_offset(i, steps) + rooms.sum::<f32>()
}

/// Takes the lyrics on screen to `pos` and to where the column is by now, without a new view.
/// False when something in them needs one.
pub fn follow(s: &Lyra, pos: f64) -> bool {
    STAGE.with_borrow(|stage| {
        for line in &stage.lines {
            let y = offset(s, line.line_idx, &stage.steps, &stage.rooms);
            line.place.set([0.0, y]);
            let (mut scale, mut raised) = (0.0, 0.0);
            let mut shown = vec![0.0; line.layers.len()];
            for ((look, layer), share) in line.looks.iter().zip(shares(s, line.line_idx)) {
                scale += look.scale * share;
                raised += look.rise * share;
                shown[*layer] += share;
            }
            line.scale.set(scale);
            // What lies over a layer hides some of it, so it shows a little stronger instead.
            let mut clear = 1.0;
            for (layer, share) in line.layers.iter().zip(shown).rev() {
                layer.shows.set((share / f32::max(clear, 1e-3)).min(1.0));
                clear -= share * layer.ink;
            }
            for voice in stage.sung.iter().filter(|v| v.line_idx == line.line_idx) {
                for p in voice.pieces.iter().flat_map(|pieces| pieces.iter()) {
                    p.pose(voice.style, raised, pos);
                }
            }
        }
        stage.sung.iter().all(|voice| voice.pieces.is_some())
    })
}

fn lru_get<T: Clone, const N: usize>(
    slot: &'static std::thread::LocalKey<RefCell<[Option<T>; N]>>,
    pred: impl Fn(&T) -> bool,
) -> Option<T> {
    slot.with(|m| {
        m.borrow()
            .iter()
            .find_map(|s| s.as_ref().filter(|v| pred(v)).cloned())
    })
}

fn lru_put<T, const N: usize>(
    slot: &'static std::thread::LocalKey<RefCell<[Option<T>; N]>>,
    val: T,
) {
    slot.with(|m| {
        let mut m = m.borrow_mut();
        m.rotate_right(1);
        m[0] = Some(val);
    });
}

fn mix_u64(acc: u64, v: u64) -> u64 {
    acc.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(v)
}

fn mix_bytes(mut acc: u64, bytes: &[u8]) -> u64 {
    acc = mix_u64(acc, bytes.len() as u64);
    for chunk in bytes.chunks(8) {
        let mut word = 0u64;
        for (j, &b) in chunk.iter().enumerate() {
            word |= u64::from(b) << (j * 8);
        }
        acc = mix_u64(acc, word);
    }
    acc
}

fn lyrics_fingerprint(ly: &Lyrics) -> u64 {
    let mut fp = mix_u64(ly.lines.len() as u64, u64::from(ly.synced));
    for line in &ly.lines {
        fp = mix_u64(fp, line.start_ms);
        fp = mix_u64(fp, line.end_ms);
        fp = mix_bytes(fp, line.text.as_bytes());
        match line.agent.as_deref() {
            Some(agent) => {
                fp = mix_u64(fp, 1);
                fp = mix_bytes(fp, agent.as_bytes());
            }
            None => fp = mix_u64(fp, 0),
        }
        fp = mix_u64(fp, line.words.len() as u64);
        for word in &line.words {
            fp = mix_u64(fp, word.start_ms);
            fp = mix_u64(fp, word.end_ms);
            fp = mix_u64(fp, u64::from(word.background));
            fp = mix_bytes(fp, word.text.as_bytes());
        }
    }
    fp
}

fn lyrics_meta(ly: &Lyrics, fp: u64) -> LyricsMeta {
    if let Some(hit) = lru_get(&META_MEMO, |m| m.fp == fp) {
        return hit;
    }
    let meta = LyricsMeta {
        fp,
        voices: ly.lines.iter().map(voices).collect::<Vec<_>>().into(),
        ends_right: ends_right_opt(&ly.lines).map(Arc::from),
    };
    lru_put(&META_MEMO, meta.clone());
    meta
}

/// Splits the backing vocals off a line, without the brackets that set them apart in running text.
fn voices(l: &LyricLine) -> Voices {
    let timed = has_words(l);
    let whole = || Voices {
        lead: l.clone(),
        backing: None,
        timed,
    };
    if !timed || l.words.iter().all(|w| w.background) {
        return whole();
    }
    let voice = |background: bool| {
        let mut words: Vec<LyricWord> = l
            .words
            .iter()
            .filter(|w| w.background == background)
            .cloned()
            .collect();
        if background {
            for w in &mut words {
                let closes = w.text.trim_end().ends_with(')');
                w.text.retain(|c| !matches!(c, '(' | ')'));
                if closes && !w.text.ends_with(char::is_whitespace) {
                    w.text.push(' ');
                }
            }
            words.retain(|w| !w.text.trim().is_empty());
        }
        if let Some(first) = words.first_mut() {
            first.text = first.text.trim_start().into();
        }
        if let Some(last) = words.last_mut() {
            last.text = last.text.trim_end().into();
        }
        LyricLine {
            text: words.iter().map(|w| w.text.as_str()).collect(),
            words,
            ..l.clone()
        }
    };
    let backing = voice(true);
    if backing.words.is_empty() {
        return whole();
    }
    Voices {
        lead: voice(false),
        backing: Some(backing),
        timed,
    }
}

fn backing_style(style: rune::TextStyle) -> rune::TextStyle {
    rune::TextStyle {
        size: style.size * BACKING,
        line_height: style.line_height * BACKING,
        ..style
    }
}

/// Identifies measurements taken in `style` with the fonts loaded right now.
fn style_hash(style: rune::TextStyle) -> u64 {
    let mut h = DefaultHasher::new();
    rune::text::font_epoch().hash(&mut h);
    style.hash(&mut h);
    h.finish()
}

fn column_layout(
    ly: &Lyrics,
    fp: u64,
    style: rune::TextStyle,
    w: f32,
    rest: f32,
    blank_h: f32,
    synced: bool,
) -> Column {
    let gap = GAP * style.size;
    let key = [
        fp,
        w.to_bits() as u64,
        blank_h.to_bits() as u64,
        style_hash(style),
        rest.to_bits() as u64,
        u64::from(synced),
    ]
    .into_iter()
    .fold(0u64, mix_u64);
    if let Some(hit) = lru_get(&COLUMN_MEMO, |c| c.key == key) {
        return hit.column;
    }
    let measure = |l: &LyricLine, style: rune::TextStyle| {
        rune::text::measure(&l.text, &[], style, Some(w))
            .1
            .max(style.line_height)
    };
    let voices = lyrics_meta(ly, fp).voices;
    let heights: Arc<[f32]> = voices
        .iter()
        .map(|v| {
            if v.lead.text.trim().is_empty() {
                blank_h
            } else {
                measure(&v.lead, style) * rest
            }
        })
        .collect();
    let backing = |b: &LyricLine| BACKING_GAP * style.size + measure(b, backing_style(style));
    let column = Column {
        tops: column_tops(&ly.lines, &heights, gap, blank_h, synced).into(),
        rooms: voices
            .iter()
            .zip(heights.iter())
            .map(|(v, h)| h / rest - h + v.backing.as_ref().map_or(0.0, backing))
            .collect(),
        heights,
    };
    lru_put(
        &COLUMN_MEMO,
        ColumnMemo {
            key,
            column: column.clone(),
        },
    );
    column
}

#[cfg(test)]
pub fn line_heights(ly: &Lyrics, style: rune::TextStyle, w: f32, blank_h: f32) -> Arc<[f32]> {
    let fp = lyrics_fingerprint(ly);
    column_layout(ly, fp, style, w, 1.0, blank_h, ly.synced).heights
}

pub fn drawer_blank_h() -> f32 {
    DRAWER_DOT * 2.2
}

pub fn big_blank_h() -> f32 {
    BIG_DOT * 2.2
}

/// Clock of the last hand-moved lyric scroller. Auto-follow waits [`HOLD_SECS`] after it.
#[derive(Clone)]
pub struct HandScroll {
    at: Rc<Cell<f64>>,
}

impl HandScroll {
    pub fn new() -> Self {
        Self {
            at: Rc::new(Cell::new(f64::NEG_INFINITY)),
        }
    }

    pub fn note(&self, by_hand: bool, now: f64) {
        if by_hand {
            self.at.set(now);
        }
    }

    pub fn clear(&self) {
        self.at.set(f64::NEG_INFINITY);
    }

    pub fn held(&self, now: f64) -> bool {
        now - self.at.get() < HOLD_SECS
    }
}

pub fn note_scroll(hand: &HandScroll, pos: rune::ScrollPos) {
    let (_, _, now) = rune::scroll_watch_state();
    let by_hand = matches!(
        pos.source,
        rune::ScrollSource::Direct | rune::ScrollSource::Momentum
    );
    hand.note(by_hand, now);
}

pub fn instrumental_gap(prev: &LyricLine, next: &LyricLine) -> bool {
    !prev.text.trim().is_empty()
        && !next.text.trim().is_empty()
        && next.start_ms.saturating_sub(prev.end_ms) >= GAP_MS
}

pub fn gap_before(lines: &[LyricLine], i: usize, synced: bool) -> bool {
    i > 0 && synced && instrumental_gap(last_voice(lines, i), &lines[i])
}

/// The line before `i` that is sung the longest: another voice can go on past the last line.
fn last_voice(lines: &[LyricLine], i: usize) -> &LyricLine {
    let before = lines[i.saturating_sub(4)..i].iter();
    before.max_by_key(|l| l.end_ms).unwrap_or(&lines[i - 1])
}

pub fn column_tops(
    lines: &[LyricLine],
    heights: &[f32],
    gap: f32,
    dot_h: f32,
    synced: bool,
) -> Vec<f32> {
    let mut tops = Vec::with_capacity(heights.len());
    let mut y = 0.0;
    for i in 0..heights.len() {
        if i > 0 {
            y += gap;
            if gap_before(lines, i, synced) {
                y += dot_h + gap;
            }
        }
        tops.push(y);
        y += heights.get(i).copied().unwrap_or(0.0);
    }
    tops
}

/// The style of the lyrics in a box, where the sung line starts in it, and the size of the others.
/// The letters are as large as Cider's in a full window and in its MiniPlayer.
fn fs_metrics(w: f32, h: f32, ty: theme::LyricsType) -> (rune::TextStyle, f32, f32) {
    let mut style = ty.style((w * 0.077).max(30.0).min(h * 0.08).clamp(24.0, 60.0));
    let (anchor, rest) = if w < MINI_W {
        (0.15, 1.0)
    } else {
        style.line_height *= 0.92;
        (BIG_ANCHOR, BIG_REST)
    };
    (style, (h * anchor - style.line_height * 0.5).max(0.0), rest)
}

pub fn fs_scroll_y(ly: &Lyrics, w: f32, h: f32, i: usize, ty: theme::LyricsType) -> f32 {
    let (style, _, rest) = fs_metrics(w, h, ty);
    let fp = lyrics_fingerprint(ly);
    let column = column_layout(ly, fp, style, w, rest, big_blank_h(), true);
    column.tops.get(i).copied().unwrap_or(0.0)
}

/// As large as in Cider's side panel, and smaller in a narrow one.
fn drawer_style(w: f32, ty: theme::LyricsType) -> rune::TextStyle {
    ty.style((w * 0.069).clamp(20.0, 25.0))
}

fn drawer_column(ly: &Lyrics, fp: u64, w: f32, ty: theme::LyricsType) -> Column {
    let style = drawer_style(w, ty);
    column_layout(ly, fp, style, w, 1.0, drawer_blank_h(), ly.synced)
}

pub fn drawer_scroll_y(ly: &Lyrics, w: f32, h: f32, i: usize, ty: theme::LyricsType) -> f32 {
    let fp = lyrics_fingerprint(ly);
    let tops = drawer_column(ly, fp, w, ty).tops;
    let anchor = if h >= 1.0 {
        DRAWER_ANCHOR.min(0.35 * h)
    } else {
        DRAWER_ANCHOR
    };
    (DRAWER_PAD_Y + tops.get(i).copied().unwrap_or(0.0) - anchor).max(0.0)
}

fn ends_right_opt(lines: &[LyricLine]) -> Option<Vec<bool>> {
    let mut order: Vec<&str> = Vec::new();
    for line in lines {
        if let Some(agent) = line.agent.as_deref()
            && !order.contains(&agent)
        {
            order.push(agent);
        }
    }
    if order.len() < 2 {
        return None;
    }
    Some(
        lines
            .iter()
            .map(|l| {
                l.agent
                    .as_deref()
                    .and_then(|a| order.iter().position(|k| *k == a))
                    .is_some_and(|at| at % 2 == 1)
            })
            .collect(),
    )
}

#[cfg(test)]
pub fn ends_right(lines: &[LyricLine]) -> Vec<bool> {
    ends_right_opt(lines).unwrap_or_else(|| vec![false; lines.len()])
}

/// How a line stands out from the others.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Look {
    /// Strength of sung and of unsung words.
    lit: f32,
    dim: f32,
    /// In ems.
    blur: f32,
    scale: f32,
    /// How far sung words stay raised.
    rise: f32,
}

/// How soft line `i` is while the column rests on `rest`. `plain` keeps every line readable, for
/// Reduce Motion and while the lyrics are scrolled by hand.
fn softness(rest: Option<Rest>, i: usize, plain: bool) -> f32 {
    match rest.map(|rest| rest.away(i)) {
        Some(away @ 1..) if !plain => BLUR[away.min(BLUR.len()) - 1],
        _ => 0.0,
    }
}

/// Line `i` over the artwork, where the lines that are not sung are `size` as large.
fn focus(rest: Option<Rest>, i: usize, plain: bool, size: f32) -> Look {
    if rest.is_some_and(|rest| rest.away(i) == 0) {
        return Look {
            lit: 1.0,
            dim: 0.38,
            blur: 0.0,
            scale: 1.0,
            rise: 1.0,
        };
    }
    let ink = if plain || rest.is_none() {
        0.5
    } else {
        REST_INK
    };
    Look {
        lit: ink,
        dim: ink,
        blur: softness(rest, i, plain),
        scale: size,
        rise: 0.0,
    }
}

/// The same in the drawer, where lines keep their size.
fn drawer_focus(rest: Option<Rest>, i: usize, plain: bool) -> Look {
    let on = if rest.is_some_and(|rest| rest.away(i) == 0) {
        1.0
    } else {
        0.0
    };
    Look {
        lit: on,
        dim: 0.0,
        blur: softness(rest, i, plain),
        scale: 1.0,
        rise: on,
    }
}

pub fn has_words(l: &LyricLine) -> bool {
    !l.words.is_empty()
        && l.words
            .iter()
            .try_fold(l.text.as_str(), |r, w| r.strip_prefix(w.text.as_str()))
            == Some("")
}

fn word_spans(l: &LyricLine, pos: f64, lit: Color, dim: Color) -> Vec<Span> {
    let mut spans = Vec::with_capacity(l.words.len() + 8);
    let mut at = 0usize;
    for w in &l.words {
        let len = w.text.len();
        let s = w.start_ms as f64;
        let e = (w.end_ms.max(w.start_ms + 1)) as f64;
        if pos >= e {
            spans.push(Span::new(at, at + len).color(lit));
        } else if pos <= s {
            spans.push(Span::new(at, at + len).color(dim));
        } else {
            let f = ((pos - s) / (e - s)) as f32;
            let visible = w.text.trim();
            let lead = w.text.len() - w.text.trim_start().len();
            let n = visible.graphemes(true).count().max(1) as f32;
            let feather = FEATHER.min(n);
            if lead > 0 {
                spans.push(Span::new(at, at + lead).color(lit));
            }
            for (k, (b, cluster)) in visible.grapheme_indices(true).enumerate() {
                let a = ((f * (n - 1.0 + feather) - k as f32) / feather).clamp(0.0, 1.0);
                let a = a * a * (3.0 - 2.0 * a);
                let start = at + lead + b;
                spans.push(Span::new(start, start + cluster.len()).color(dim.mix(lit, a)));
            }
            let tail = lead + visible.len();
            if tail < len {
                spans.push(Span::new(at + tail, at + len).color(dim));
            }
        }
        at += len;
    }
    spans
}

fn smooth(f: f64) -> f32 {
    let f = f.clamp(0.0, 1.0) as f32;
    f * f * (3.0 - 2.0 * f)
}

/// The end of the last word begun by `pos`, so that Reduce Motion lights whole words at once.
pub fn whole_words(l: &LyricLine, pos: f64) -> f64 {
    let begun = l.words.iter().rfind(|w| w.start_ms as f64 <= pos);
    begun.map_or(l.start_ms as f64, |w| w.end_ms as f64)
}

/// When a word that has been sung stops moving.
pub fn settles_at(w: &LyricWord) -> f64 {
    let (start, end) = (w.start_ms as f64, w.end_ms as f64);
    let glow = if end - start >= HELD_MS {
        GLOW_FADE_MS
    } else {
        0.0
    };
    (start + RISE_MS).max(end + glow)
}

impl Word {
    fn start(&self) -> f64 {
        self.syllables[0].0
    }

    fn end(&self) -> f64 {
        self.syllables[self.syllables.len() - 1].1
    }

    fn held(&self) -> bool {
        self.end() - self.start() >= HELD_MS
    }

    /// Where the light has got to across the word. It starts and ends a `feather` outside it.
    fn edge(&self, pos: f64, feather: f32) -> f32 {
        let last = self.syllables.len() - 1;
        let mut at = -feather;
        for (k, &(start, end, left, right)) in self.syllables.iter().enumerate() {
            if pos < start {
                break;
            }
            let from = if k == 0 { -feather } else { left };
            let to = if k == last { self.w + feather } else { right };
            at = from + (to - from) * ((pos - start) / (end - start).max(1.0)).min(1.0) as f32;
        }
        at
    }

    /// How much a held letter that was reached at `from` swells and glows.
    fn glow(&self, from: f64, pos: f64) -> f32 {
        if !self.held() {
            return 0.0;
        }
        let held = self.end() - self.start();
        smooth((pos - from) / (held * 0.6).min(900.0))
            * (1.0 - smooth((pos - self.end()) / GLOW_FADE_MS))
            * (0.5 + 0.5 * ((held - HELD_MS) / 1_000.0).min(1.0) as f32)
    }
}

impl Piece {
    /// Half the width over which the light fades out ahead of the voice.
    fn feather(&self, style: rune::TextStyle) -> f32 {
        (style.size * 0.44).min(self.word.w * 0.45)
    }

    /// Takes the piece to where it is at `pos`, in a line that is raised by `raised` of its rise.
    fn pose(&self, style: rune::TextStyle, raised: f32, pos: f64) {
        let size = style.size;
        let feather = self.feather(style);
        let lit = self.word.edge(pos, feather) - self.x + feather;
        // Once the fade has left the piece, its width stops changing.
        let lit = lit.clamp(0.0, self.w + 2.0 * feather);
        let rise = 1.0 - (1.0 - ((pos - self.start) / RISE_MS).clamp(0.0, 1.0) as f32).powi(3);
        let glow = self.word.glow(self.start, pos) * raised;
        let grow = 0.07 * glow;
        // Letters swell about the middle of their word, so they spread instead of colliding.
        let spread = (self.x + self.w * 0.5 - self.word.w * 0.5) * grow;
        let lift = -size * 0.045 * rise * raised - size * 0.02 * glow;
        self.pose.lift.set([spread, lift]);
        self.pose.lit.set([0.0, 0.0, lit, style.line_height]);
        self.pose.swell.set(1.0 + grow);
        self.pose.halo.set(0.6 * glow);
    }
}

/// The narrowest `text` can be in as few rows as it takes in `width`, so that they come out about
/// as long as each other, as on the iPhone.
fn balanced(text: &str, style: rune::TextStyle, width: f32) -> f32 {
    let height = |w: f32| rune::text::measure(text, &[], style, Some(w)).1;
    let least = height(width);
    if least < style.line_height * 1.5 {
        return width;
    }
    let words = text.split_whitespace();
    let longest = words.map(|word| rune::text::advance(word, style));
    let mut low = longest.fold(width * 0.5, f32::max).ceil();
    let mut high = width;
    while high - low > 4.0 {
        let mid = (low + high) * 0.5;
        if height(mid) > least {
            low = mid;
        } else {
            high = mid;
        }
    }
    high
}

/// Scripts whose letters join up are never taken apart.
fn letters_stand_alone(s: &str) -> bool {
    s.chars().all(
        |c| matches!(c as u32, 0..=0x58f | 0x1e00..=0x20ff | 0x3040..=0x9fff | 0xac00..=0xd7a3),
    )
}

struct Ink {
    fp: u64,
    line_idx: usize,
    lit: Color,
    dim: Color,
    style: rune::TextStyle,
    width: f32,
    end: bool,
    rise: f32,
    blur: f32,
}

impl Ink {
    /// `e` in `color`, as soft as the line is. The softness comes from blurred letter shapes that
    /// are kept in the glyph atlas: `El::blur` would repaint the window while the lines move.
    fn paint(&self, e: El, color: Color) -> El {
        if self.blur > 0.0 {
            e.color(Color::TRANSPARENT).text_shadow(
                0.0,
                0.0,
                self.blur * self.style.size * 2.0,
                color,
            )
        } else {
            e.color(color)
        }
    }

    fn base(&self, l: &LyricLine) -> El {
        let spare = self.width - balanced(&l.text, self.style, self.width);
        let e = text(l.text.as_str()).font(self.style).w(self.width).wrap();
        if self.end {
            e.pl(spare).align(rune::Align::End)
        } else {
            e.pr(spare).align(rune::Align::Start)
        }
    }

    /// Every word of `l` in its place, or `None` when the line has to be drawn whole.
    fn place(&self, l: &LyricLine) -> Option<Rc<[Piece]>> {
        let key = [
            self.fp,
            self.line_idx as u64,
            self.width.to_bits() as u64,
            style_hash(self.style),
            u64::from(self.end),
        ]
        .into_iter()
        .fold(0u64, mix_u64);
        if let Some(hit) = lru_get(&PLACED_MEMO, |p| p.key == key) {
            return hit.pieces;
        }
        let pieces = self.place_words(l).map(Rc::from);
        lru_put(
            &PLACED_MEMO,
            Placed {
                key,
                pieces: pieces.clone(),
            },
        );
        pieces
    }

    fn place_words(&self, l: &LyricLine) -> Option<Vec<Piece>> {
        // Right-to-left text cannot be placed by measuring from the left.
        if l.text
            .chars()
            .any(|c| matches!(c as u32, 0x590..=0x8ff | 0xfb1d..=0xfeff))
        {
            return None;
        }
        let caret =
            |s: &str, i| rune::text::measure_byte_x_with(s, i, self.style, Default::default());
        let wrap = balanced(&l.text, self.style, self.width);
        let rows = rune::text::measure_line_metrics(&l.text, self.style, Some(wrap));
        let mut syllables = Vec::with_capacity(l.words.len());
        let mut byte = 0;
        for w in &l.words {
            let lead = w.text.len() - w.text.trim_start().len();
            let from = byte + lead;
            syllables.push((from, from + w.text.trim().len(), w));
            byte += w.text.len();
        }
        let mut pieces = Vec::with_capacity(l.words.len() + 8);
        for (a, text) in l
            .text
            .split_whitespace()
            .map(|word| (word.as_ptr() as usize - l.text.as_ptr() as usize, word))
        {
            let b = a + text.len();
            let row = rows
                .iter()
                .find(|r| r.range.start <= a && b <= r.range.end)?;
            let row_text = l.text[row.range.clone()].trim_end();
            let inset = if self.end {
                (self.width - rune::text::advance(row_text, self.style)).max(0.0)
            } else {
                0.0
            };
            let word = Word {
                x: inset + caret(row_text, a - row.range.start),
                w: rune::text::advance(text, self.style),
                syllables: syllables
                    .iter()
                    .filter(|(from, to, _)| from < to && *from < b && a < *to)
                    .map(|(from, to, w)| {
                        (
                            w.start_ms as f64,
                            w.end_ms as f64,
                            caret(text, from.max(&a) - a),
                            caret(text, to.min(&b) - a),
                        )
                    })
                    .collect(),
            };
            if word.syllables.is_empty() || word.w < 1.0 || word.x + word.w > self.width + 2.0 {
                return None;
            }
            let word = Rc::new(word);
            let held = word.end() - word.start();
            let letters: Vec<_> = text.grapheme_indices(true).collect();
            if held < HELD_MS || letters.len() < 2 || !letters_stand_alone(text) {
                pieces.push(Piece {
                    a,
                    b,
                    x: 0.0,
                    y: row.block_min,
                    w: word.w,
                    start: word.start(),
                    word,
                    pose: Pose::new(),
                });
                continue;
            }
            for (k, (at, letter)) in letters.iter().enumerate() {
                let x = caret(text, *at);
                pieces.push(Piece {
                    a: a + at,
                    b: a + at + letter.len(),
                    x,
                    y: row.block_min,
                    w: caret(text, at + letter.len()) - x,
                    start: word.start() + held * k as f64 / letters.len() as f64,
                    word: Rc::clone(&word),
                    pose: Pose::new(),
                });
            }
        }
        Some(pieces)
    }

    fn piece(&self, l: &LyricLine, p: &Piece) -> El {
        let ink = |color| text(&l.text[p.a..p.b]).font(self.style).w(p.w).color(color);
        let mut e = el()
            .key(format!("w{}", p.a))
            .w(p.w)
            .pin(Some(p.word.x + p.x), Some(p.y), None, None)
            .a11y_hidden()
            .live_offset(&p.pose.lift)
            .pixel_snap_offset(false)
            .child(ink(self.dim))
            .child(
                el().pin(Some(0.0), Some(0.0), None, None)
                    .clip_fade_x_linear(0.0, 2.0 * p.feather(self.style))
                    .live_rect(&p.pose.lit)
                    .child(ink(self.lit)),
            );
        if p.word.held() {
            e = e.origin(0.5, 0.75).live_scale(&p.pose.swell).child(
                ink(Color::TRANSPARENT)
                    .pin(Some(0.0), Some(0.0), None, None)
                    .text_shadow(0.0, 0.0, self.style.size * 0.42, self.lit)
                    .live_opacity(&p.pose.halo),
            );
        }
        e
    }

    /// One voice of a line. `pos` is the playhead while its words light up one by one.
    fn voice(&self, l: &LyricLine, pos: Option<f64>, reduced: bool) -> El {
        let Some(pos) = pos else {
            return self.paint(self.base(l), self.lit);
        };
        let pieces = (!reduced).then(|| self.place(l)).flatten();
        STAGE.with_borrow_mut(|stage| {
            stage.sung.push(Sung {
                line_idx: self.line_idx,
                pieces: pieces.clone(),
                style: self.style,
            });
        });
        let Some(pieces) = pieces else {
            return self
                .base(l)
                .color(self.dim)
                .spans(word_spans(l, pos, self.lit, self.dim));
        };
        // The whole line, unseen, keeps the height and wrapping it has at rest.
        el().w(self.width)
            .child(self.base(l).color(Color::TRANSPARENT))
            .children(pieces.iter().map(|p| self.piece(l, p)))
    }

    /// A line that is being sung, with its backing vocals hanging under it: they take no room, the
    /// lines below move out of their way.
    fn render(&self, v: &Voices, pos: f64, reduced: bool) -> El {
        let lead = self.voice(&v.lead, Some(pos), reduced);
        let Some(backing) = &v.backing else {
            return lead;
        };
        let under = Ink {
            fp: !self.fp,
            style: backing_style(self.style),
            lit: self.dim.mix(self.lit, BACKING_INK),
            dim: self.dim.alpha(self.dim.a * 0.6),
            ..*self
        };
        col().w(self.width).child(lead).child(
            el().h(0.0)
                .child(el().pt(BACKING_GAP * self.style.size).child(under.voice(
                    backing,
                    Some(pos),
                    reduced,
                ))),
        )
    }
}

fn seek_on_press(el: El, start: f64) -> El {
    el.role("button")
        .on_press(move |s: &mut Lyra, tx: &mut rune::Tx| {
            s.lyric_hand.clear();
            s.seek_ms(start);
            s.follow_lyrics(tx);
        })
}

fn is_end(meta: &LyricsMeta, i: usize) -> bool {
    meta.ends_right
        .as_deref()
        .and_then(|r| r.get(i).copied())
        .unwrap_or(false)
}

/// `e` on its way to its place in the column.
fn carried(e: El, line: Carried) -> El {
    let mut e = e.live_offset(&line.place).pixel_snap_offset(false);
    if !line.looks.is_empty() {
        e = e.live_scale(&line.scale);
    }
    STAGE.with_borrow_mut(|stage| stage.lines.push(line));
    e
}

/// One synced line in every one of its `looks`. In a look that is sung its words move; the others
/// are memoized.
fn line(
    s: &Lyra,
    key: String,
    (line_idx, v): (usize, &Voices),
    looks: Vec<Look>,
    ink: impl Fn(Look) -> Ink,
    ver: impl Hash + Copy + 'static,
) -> El {
    let start = v.lead.start_ms as f64;
    let mut e = el()
        .key(key)
        .label(v.lead.text.clone())
        .hover_brightness(1.12);
    let mut line = Carried::new(line_idx);
    for look in looks {
        if let Some(&(_, layer)) = line.looks.iter().find(|(l, _)| *l == look) {
            line.looks.push((look, layer));
            continue;
        }
        let ink = ink(look);
        let body = if ink.rise > 0.0 && v.timed {
            let mut pos = s.progress.position_ms(s.clock);
            if s.reduce_motion {
                pos = whole_words(&v.lead, pos);
            }
            seek_on_press(ink.render(v, pos, s.reduce_motion), start).key("line")
        } else {
            let ver = (
                (ink.fp, ink.line_idx, ink.width.to_bits(), ink.end),
                style_hash(ink.style),
                (kit::color_bits(ink.lit), ink.blur.to_bits()),
                ver,
            );
            memo("line", ver, || {
                seek_on_press(ink.voice(&v.lead, None, false), start)
            })
        };
        let layer = Layer {
            ink: ink.dim.a,
            shows: Live::new(1.0),
        };
        let mut body = el()
            .key(format!(
                "{:x}-{:x}",
                look.lit.to_bits(),
                look.blur.to_bits()
            ))
            .w(ink.width)
            .live_opacity(&layer.shows)
            .child(body);
        if !line.layers.is_empty() {
            body = body.pin(Some(0.0), Some(0.0), None, None);
        }
        e = e.w(ink.width).child(body);
        line.looks.push((look, line.layers.len()));
        line.layers.push(layer);
    }
    carried(e, line)
}

// ── Drawer ───────────────────────────────────────────────────────────────────

pub fn drawer(s: &Lyra, w: f32, t: Theme) -> El {
    let Some(ly) = s.current_lyrics() else {
        if s.lyrics_loading() {
            return el();
        }
        return kit::empty_state(
            "no-lyrics",
            &icons::LYRICS,
            "No lyrics available",
            "Play a song with synced lyrics to follow along here.",
            t,
        );
    };
    let (cur, pos, animate) = (
        s.lyric_line,
        s.progress.position_ms(s.clock),
        s.is_playing() && !s.reduce_motion,
    );
    let ty = s.lyrics_type();
    let drawer_style = drawer_style(w, ty);
    let plain = s.reduce_motion || s.lyric_hand.held(s.clock);
    let fp = lyrics_fingerprint(ly);
    let meta = lyrics_meta(ly, fp);
    // Synced lyrics end with room for the last line to reach the anchor like any other.
    let foot = if ly.synced { s.drawer_lyric_h } else { 0.0 };
    let steps = s.lyric_steps(|n| drawer_scroll_y(ly, w, s.drawer_lyric_h, n, ty));
    STAGE.set(Stage {
        steps,
        rooms: drawer_column(ly, fp, w, ty).rooms,
        ..Stage::default()
    });
    let mut c = col()
        .key("lyrics-compact")
        .w_full()
        .px(DRAWER_PAD_X)
        .pt(DRAWER_PAD_Y)
        .pb(DRAWER_PAD_Y + 16.0 + foot)
        .gap(GAP * drawer_style.size);
    for (i, l) in ly.lines.iter().enumerate() {
        if gap_before(&ly.lines, i, ly.synced) {
            let in_gap = pos >= last_voice(&ly.lines, i).end_ms as f64 && pos < l.start_ms as f64;
            c = c.child(carried(
                breath_dots(
                    &format!("g{i}"),
                    DRAWER_DOT,
                    in_gap,
                    in_gap && animate,
                    if in_gap { t.text } else { t.text3 },
                ),
                Carried::new(i),
            ));
        }
        let on = cur == Some(i);
        if l.text.trim().is_empty() {
            c = c.child(carried(
                breath_dots(
                    &format!("l{i}"),
                    DRAWER_DOT,
                    on,
                    on && animate,
                    if on { t.text } else { t.text3 },
                ),
                Carried::new(i),
            ));
            continue;
        }
        if !ly.synced {
            c = c.child(memo(
                format!("l{i}"),
                (fp, i, w.to_bits(), ty, kit::color_bits(t.text2)),
                || {
                    text(l.text.as_str())
                        .font(drawer_style)
                        .color(t.text2)
                        .w(w)
                        .wrap()
                        .selectable(true)
                },
            ));
            continue;
        }
        c = c.child(line(
            s,
            format!("l{i}"),
            (i, &meta.voices[i]),
            rests(s).map(|rest| drawer_focus(rest, i, plain)).collect(),
            |look| Ink {
                fp,
                line_idx: i,
                lit: t.text3.mix(t.text, look.lit),
                dim: t.text3,
                style: drawer_style,
                width: w,
                end: is_end(&meta, i),
                rise: look.rise,
                blur: look.blur,
            },
            kit::color_bits(t.text2),
        ));
    }
    follow(s, pos);
    c
}

// ── Full screen ──────────────────────────────────────────────────────────────

pub fn big(s: &Lyra, w: f32, h: f32, reduced: bool) -> El {
    let Some(ly) = s.current_lyrics() else {
        let none = (!s.lyrics_loading()).then(|| {
            kit::dark_empty_state(
                Some(&icons::LYRICS),
                "No lyrics available",
                "Lyrics will appear here when provided for this song.",
            )
        });
        return el().key("fs-lyrics").w(w).h(h).center().child_opt(none);
    };
    let ty = s.lyrics_type();
    let (style, lead, rest_size) = fs_metrics(w, h, ty);
    let gap = GAP * style.size;
    let fp = lyrics_fingerprint(ly);
    if !ly.synced {
        let mut c = col().key("lyric-col").w(w).gap(gap).py(h * 0.12);
        for (i, l) in ly.lines.iter().enumerate() {
            c = c.child(memo(
                format!("L{i}"),
                (fp, i, w.to_bits(), ty, style.size.to_bits()),
                || {
                    if l.text.trim().is_empty() {
                        el().h(style.line_height * 0.5)
                    } else {
                        text(l.text.as_str())
                            .font(style)
                            .color(Color::WHITE.alpha(0.82))
                            .w(w)
                            .wrap()
                            .selectable(true)
                    }
                },
            ));
        }
        return el()
            .key("fs-lyrics")
            .w(w)
            .h(h)
            .clip_rounded(0.0)
            .child(kit::scroll_col("fs-lyrics-plain", 48.0).h_full().child(c));
    }

    let (cur, pos, animate) = (
        s.lyric_line,
        s.progress.position_ms(s.clock),
        s.is_playing() && !reduced,
    );
    let meta = lyrics_meta(ly, fp);
    let Column { heights, rooms, .. } =
        column_layout(ly, fp, style, w, rest_size, big_blank_h(), true);
    let plain = reduced || s.lyric_hand.held(s.clock);
    let steps = s.lyric_steps(|n| fs_scroll_y(ly, w, h, n, ty));
    STAGE.set(Stage {
        steps,
        rooms,
        ..Stage::default()
    });
    let mut c = col()
        .key("lyric-col")
        .w(w + 2.0 * BLEED)
        .px(BLEED)
        .gap(gap)
        .pt(lead)
        .pb((h - lead).max(0.0));
    for (i, l) in ly.lines.iter().enumerate() {
        if gap_before(&ly.lines, i, true) {
            let in_gap = pos >= last_voice(&ly.lines, i).end_ms as f64 && pos < l.start_ms as f64;
            c = c.child(carried(
                breath_dots(
                    &format!("G{i}"),
                    BIG_DOT,
                    in_gap,
                    in_gap && animate,
                    Color::WHITE,
                ),
                Carried::new(i),
            ));
        }
        let on = cur == Some(i);
        if l.text.trim().is_empty() {
            c = c.child(carried(
                breath_dots(&format!("L{i}"), BIG_DOT, on, on && animate, Color::WHITE)
                    .h(heights[i]),
                Carried::new(i),
            ));
            continue;
        }
        let end = is_end(&meta, i);
        let line = line(
            s,
            format!("L{i}"),
            (i, &meta.voices[i]),
            rests(s)
                .map(|rest| focus(rest, i, plain, rest_size))
                .collect(),
            |look| Ink {
                fp,
                line_idx: i,
                lit: Color::WHITE.alpha(look.lit),
                dim: Color::WHITE.alpha(look.dim),
                style,
                width: w,
                end,
                rise: look.rise,
                blur: look.blur,
            },
            (),
        );
        // Lines shrink into the height they have at rest, so the gaps between them stay the same.
        let side = if end { 1.0 } else { 0.0 };
        c = c.child(line.h(heights[i]).origin(side, 0.0));
    }
    follow(s, pos);
    let hand = s.lyric_hand.clone();
    let (top, bottom) = if w < MINI_W {
        (0.08, 0.1)
    } else {
        (0.16, 0.22)
    };
    let column = col()
        .key(FS_SCROLL)
        .absolute(-BLEED, 0.0)
        .w(w + 2.0 * BLEED)
        .h(h)
        .min_h(0.0)
        .clip_rounded(0.0)
        .mask_fade_y(top, bottom)
        .scroll(rune::ScrollSpec {
            stick_bottom: false,
        })
        .on_scroll_offset(move |pos| note_scroll(&hand, pos))
        .on_layout_tx(|app: &mut Lyra, rect, tx| {
            app.note_fs_lyric_box(rect[2] - 2.0 * BLEED, rect[3], tx);
        })
        .child(c);
    el().w(w).h(h).child(column)
}

static BREATH: [Beat; 3] = [
    Beat::new(0.0).scale(0.75).opacity(0.35),
    Beat::new(0.9).scale(1.12).opacity(1.0),
    Beat::new(1.8).scale(0.75).opacity(0.35),
];

fn breath_dots(key: &str, size: f32, lit: bool, animate: bool, color: Color) -> El {
    let mut r = row()
        .key(key)
        .gap(size * 0.75)
        .h(size * 2.2)
        .center_y()
        .label("Instrumental");
    for i in 0..3 {
        let d = el()
            .size(size, size)
            .radius(size / 2.0)
            .fill(color.alpha(if lit { 0.95 } else { 0.35 }));
        r = r.child(if animate {
            d.looping(LoopSpec::sequence(
                Sequence::new(&BREATH).repeating().delay(0.28 * i as f64),
            ))
        } else {
            d
        });
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::Start;
    use lyra_core::LyricWord;

    fn line() -> LyricLine {
        let words = ["Hold ", "the ", "signal"];
        let mut t = 0;
        LyricLine {
            start_ms: 0,
            end_ms: 3000,
            text: words.concat(),
            agent: None,
            words: words
                .iter()
                .map(|w| {
                    t += 1000;
                    LyricWord {
                        start_ms: t - 1000,
                        end_ms: t,
                        text: w.to_string(),
                        background: false,
                    }
                })
                .collect(),
        }
    }

    #[test]
    fn spans_cover_line_and_sweep() {
        let l = line();
        assert!(has_words(&l));
        let (lit, dim) = (Color::WHITE, Color::WHITE.alpha(0.3));
        let sp = word_spans(&l, 1500.0, lit, dim);
        assert_eq!(sp.first().unwrap().start, 0);
        assert_eq!(sp.last().unwrap().end as usize, l.text.len());
        assert_eq!(sp[0].color, Some(lit));
        assert_eq!(sp.last().unwrap().color, Some(dim));
        let mid: Vec<_> = sp.iter().filter(|s| s.start >= 5 && s.end <= 9).collect();
        assert!(mid.len() > 1);
        assert_ne!(mid.first().unwrap().color, mid.last().unwrap().color);
    }

    #[test]
    fn a_single_grapheme_uses_the_entire_word_duration() {
        let mut l = line();
        l.words.truncate(1);
        l.text = "e\u{301}  ".into();
        l.words[0].text = l.text.clone();
        let (lit, dim) = (Color::WHITE, Color::WHITE.alpha(0.4));
        let mid = word_spans(&l, 500.0, lit, dim);
        assert_eq!(mid[0].end, 3);
        assert_eq!(mid[0].color, Some(dim.mix(lit, 0.5)));
        assert_eq!(mid.last().unwrap().end as usize, l.text.len());
        assert_ne!(word_spans(&l, 850.0, lit, dim)[0].color, Some(lit));
    }

    #[test]
    fn a_word_rises_once_and_only_held_words_glow() {
        let word = |end: f64| Word {
            x: 0.0,
            w: 80.0,
            syllables: vec![(0.0, end * 0.4, 0.0, 30.0), (end * 0.5, end, 30.0, 80.0)],
        };
        let short = word(400.0);
        assert_eq!(short.edge(-1.0, 8.0), -8.0);
        assert_eq!(
            short.edge(180.0, 8.0),
            30.0,
            "the light waits between syllables"
        );
        assert_eq!(short.edge(400.0, 8.0), 88.0);
        assert!((0..1_000).all(|ms| short.glow(0.0, f64::from(ms)) == 0.0));
        let held = word(2_000.0);
        assert_eq!(held.glow(0.0, 0.0), 0.0);
        assert_eq!(held.glow(0.0, 1_500.0), 1.0);
        assert_eq!(held.glow(0.0, 2_000.0 + GLOW_FADE_MS), 0.0);
        let sung = |start_ms, end_ms| {
            settles_at(&LyricWord {
                start_ms,
                end_ms,
                ..Default::default()
            })
        };
        assert_eq!(sung(1_000, 1_200), 1_000.0 + RISE_MS);
        assert_eq!(sung(1_000, 3_000), 3_000.0 + GLOW_FADE_MS);
        assert_eq!(softness(Rest::new([3]), 5, true), 0.0);
    }

    #[test]
    fn mismatched_words_fall_back() {
        let mut l = line();
        l.words[0].text = "Cold ".into();
        assert!(!has_words(&l));
        l.words.pop();
        assert!(!has_words(&l));
    }

    #[test]
    fn backing_vocals_leave_the_line_and_lose_their_brackets() {
        let mut l = line();
        for (text, start_ms) in [(" (oh", 3_000), (" yeah)", 3_200), (" (oh)", 3_400)] {
            l.words.push(LyricWord {
                start_ms,
                end_ms: start_ms + 200,
                text: text.into(),
                background: true,
            });
        }
        l.text = l.words.iter().map(|w| w.text.as_str()).collect();
        let v = voices(&l);
        assert_eq!(v.lead.text, "Hold the signal");
        assert!(has_words(&v.lead));
        let backing = v.backing.expect("a backing voice");
        assert_eq!(
            backing.text.split_whitespace().collect::<Vec<_>>(),
            ["oh", "yeah", "oh"]
        );
        assert!(has_words(&backing));
        for w in &mut l.words {
            w.background = true;
        }
        assert!(
            voices(&l).backing.is_none(),
            "a line of its own stays whole"
        );
    }

    #[test]
    fn the_lines_below_make_room_for_backing_vocals_only_while_they_are_sung() {
        use crate::app::Saved;
        use crate::backend::Backend;

        let mut lines = vec![line(), line(), line()];
        lines[1].text += " (oh)";
        lines[1].words.push(LyricWord {
            start_ms: 3_000,
            end_ms: 3_200,
            text: " (oh)".into(),
            background: true,
        });
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let style = theme::LyricsFont::Sans.style(32.0);
        let fp = lyrics_fingerprint(&ly);
        let Column { rooms, .. } = column_layout(&ly, fp, style, 420.0, 1.0, 24.0, true);
        assert!(rooms[0] == 0.0 && rooms[1] > style.size * BACKING);

        let mut s = Lyra::new(Backend::mock(), Saved::default());
        let mut down = |sung| {
            s.lyric_rest = Rest::new([sung]);
            [0, 1, 2].map(|i| offset(&s, i, &[], &rooms))
        };
        assert_eq!(down(0), [0.0; 3]);
        assert_eq!(down(1), [0.0, 0.0, rooms[1]]);
        assert_eq!(down(2), [0.0; 3]);
    }

    #[test]
    fn the_space_between_lines_is_the_same_however_often_they_wrap() {
        use crate::app::Saved;
        use crate::backend::Backend;

        let mut lines = vec![line(), line(), line(), line()];
        lines[1].text = "a line that is much too long for the column it is in".into();
        lines[2].text = lines[1].text.repeat(3);
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let style = theme::LyricsFont::Sans.style(40.0);
        let fp = lyrics_fingerprint(&ly);
        let c = column_layout(&ly, fp, style, 420.0, BIG_REST, 24.0, true);
        assert!(c.heights[2] > c.heights[1] && c.heights[1] > c.heights[0]);
        let mut s = Lyra::new(Backend::mock(), Saved::default());
        for sung in 0..4 {
            s.lyric_rest = Rest::new([sung]);
            let top = |i| c.tops[i] + offset(&s, i, &[], &c.rooms);
            for i in 0..3 {
                let size = if i == sung { 1.0 / BIG_REST } else { 1.0 };
                let gap = top(i + 1) - top(i) - c.heights[i] * size;
                assert!(
                    (gap - GAP * 40.0).abs() < 0.01,
                    "{gap} under {i}, {sung} sung"
                );
            }
        }
    }

    #[test]
    fn the_rows_of_a_line_are_about_as_long_as_each_other() {
        let style = theme::LyricsFont::Sans.style(40.0);
        let whole = "Pray for me now, pray for me now";
        let width = rune::text::advance("Pray for me now, pray for me", style) + 4.0;
        let wrap = balanced(whole, style, width);
        let rows = rune::text::measure_line_metrics(whole, style, Some(wrap));
        let rows: Vec<_> = rows.iter().map(|r| whole[r.range.clone()].trim()).collect();
        assert_eq!(rows, ["Pray for me now,", "pray for me now"]);
        assert_eq!(balanced("Pray for me", style, width), width);
        assert_eq!(balanced(&"o".repeat(80), style, width), width);
    }

    #[test]
    fn a_second_singer_aligns_to_the_end() {
        let mut a = line();
        let mut b = line();
        a.agent = Some("v1".into());
        b.agent = Some("v2".into());
        let lines = vec![a.clone(), b, a];
        assert_eq!(ends_right(&lines), vec![false, true, false]);
        assert_eq!(ends_right(&lines[..1]), vec![false]);
    }

    #[test]
    fn a_long_gap_inserts_room_for_the_dots() {
        let mut a = line();
        let mut b = line();
        a.end_ms = 1_000;
        b.start_ms = 8_000;
        b.end_ms = 9_000;
        let lines = [a, b];
        let heights = [20.0, 30.0];
        let tops = column_tops(&lines, &heights, 10.0, 12.0, true);
        assert_eq!(tops, vec![0.0, 20.0 + 10.0 + 12.0 + 10.0]);
    }

    #[test]
    fn a_hand_scroll_holds_follow_and_programmatic_scrolls_do_not() {
        let hand = HandScroll::new();
        hand.note(false, 5.0);
        assert!(!hand.held(5.0), "programmatic scroll counted as the user");
        hand.note(true, 10.0);
        assert!(hand.held(14.0));
        assert!(!hand.held(16.0));
        hand.note(false, 20.0);
        assert!(!hand.held(20.0));
        hand.note(true, 22.0);
        assert!(hand.held(22.0));
        hand.clear();
        assert!(!hand.held(22.0));
    }

    #[test]
    fn measuring_the_same_column_again_reuses_the_heights() {
        let lines: Vec<_> = (0..80)
            .map(|i| {
                let mut l = line();
                l.text = format!("line {i} holds a few words of a verse");
                l.start_ms = i * 1000;
                l
            })
            .collect();
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let style = theme::LyricsFont::Sans.style(32.0);
        // The first use of a font loads it, which outdates what was measured before.
        line_heights(&ly, style, 420.0, 24.0);
        let first = line_heights(&ly, style, 420.0, 24.0);
        for _ in 0..30 {
            let cached = line_heights(&ly, style, 420.0, 24.0);
            assert!(
                Arc::ptr_eq(&cached, &first),
                "identical column measurement must reuse the cached Arc<[f32]>"
            );
        }
        let resized = line_heights(&ly, style, 480.0, 24.0);
        assert!(
            !Arc::ptr_eq(&resized, &first),
            "different width must compute a separate column layout"
        );
    }

    #[test]
    fn fullscreen_lyrics_can_scroll_by_wheel() {
        use crate::app::{Load, Panel, Saved};
        use crate::backend::Backend;
        use rune::{Env, Runtime, WheelEvent};

        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.boot();
        s.fullscreen = true;
        s.fs_panel = Panel::Lyrics;
        let track = lyra_core::Track {
            id: "t1".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            duration_ms: 180_000,
            ..Default::default()
        };
        s.play_tracks(vec![track], Start::Track(0));
        let lines: Vec<LyricLine> = (0..40)
            .map(|i| LyricLine {
                start_ms: i * 4000,
                end_ms: i * 4000 + 3500,
                text: format!("Line {i} of synced fullscreen lyrics that wraps nicely"),
                agent: None,
                words: Vec::new(),
            })
            .collect();
        s.lyrics.insert(
            "t1".into(),
            Load::Ready(Lyrics {
                synced: true,
                lines,
            }),
        );
        s.lyric_line = Some(0);
        s.lyric_rest = Rest::new([0]);

        let mut rt = Runtime::new(s, crate::ui::view, (1280.0, 800.0), Env::default());
        rt.frame(0.0);
        rt.frame(0.016);
        let max = rt.scroll_max_f64(FS_SCROLL);
        let off0 = rt.scroll_offset_f64(FS_SCROLL);
        assert!(
            max.map(|m| m.1).unwrap_or(0.0) > 500.0,
            "no vertical scroll range: {max:?}"
        );
        assert!(!rt.state.lyric_hand.held(0.016));
        rt.wheel_event(WheelEvent::new(0.0, -180.0).at(900.0, 400.0));
        for _ in 0..20 {
            rt.frame(0.016);
        }
        let off1 = rt.scroll_offset_f64(FS_SCROLL);
        assert!(
            off1.map(|o| o.1).unwrap_or(0.0) > 20.0,
            "off0={off0:?} off1={off1:?}"
        );
        assert!(rt.state.lyric_hand.held(0.35));
    }

    #[test]
    fn singing_and_moving_lines_need_no_new_view() {
        use crate::app::{Load, Panel, Saved};
        use crate::backend::Backend;
        use rune::{Env, Runtime, Tx};

        let mut s = Lyra::new(Backend::mock(), Saved::default());
        s.sync = true;
        s.fullscreen = true;
        s.fs_panel = Panel::Lyrics;
        let track = lyra_core::Track {
            id: "t1".into(),
            duration_ms: 180_000,
            ..Default::default()
        };
        s.play_tracks(vec![track], Start::Track(0));
        let lines = (0..4)
            .map(|i| {
                let mut l = line();
                l.start_ms += i * 3_000;
                l.end_ms += i * 3_000;
                for w in &mut l.words {
                    w.start_ms += i * 3_000;
                    w.end_ms += i * 3_000;
                }
                l
            })
            .collect();
        let synced = true;
        s.lyrics
            .insert("t1".into(), Load::Ready(Lyrics { synced, lines }));
        s.status.state = lyra_core::PlayerState::Playing;
        s.progress.sync(0.0, 180_000.0, true, 0.0);

        let mut rt = Runtime::new(s, crate::ui::view, (1280.0, 800.0), Env::default());
        let mut tx = Tx::default();
        let (mut views, mut moved, mut lit) = (0, 0, 0.0);
        for ms in (0..5_500).step_by(8) {
            if rt.state.tick(f64::from(ms) / 1000.0, &mut tx) {
                rt.invalidate();
                rt.frame(0.008);
                views += 1;
            }
            STAGE.with_borrow(|stage| {
                moved += usize::from(stage.lines[1].place.get()[1] > 1.0);
                if ms < 900 {
                    let now = stage.sung[0].pieces.as_ref().unwrap()[0].pose.lit.get()[2];
                    assert!(now >= lit, "the light went back from {lit} to {now}");
                    lit = now;
                }
                // Layers that lie over each other show as much ink as one line half way between.
                for line in &stage.lines {
                    let over = line.layers.iter().fold(0.0, |under, l| {
                        let ink = l.ink * l.shows.get();
                        ink + (1.0 - ink) * under
                    });
                    let mut mixed = 0.0;
                    for ((_, k), share) in line.looks.iter().zip(shares(&rt.state, line.line_idx)) {
                        mixed += line.layers[*k].ink * share;
                    }
                    assert!((over - mixed).abs() < 0.01, "{over} for {mixed} at {ms}");
                }
            });
        }
        assert!(
            lit > 20.0 && moved > 20,
            "{lit} points lit, {moved} frames moved"
        );
        assert!(views < 12, "{views} views for one change of line");
    }

    #[test]
    fn lyrics_fingerprint_distinguishes_text_agent_and_word_changes() {
        let base = line();
        let fp = |l: LyricLine| {
            lyrics_fingerprint(&Lyrics {
                synced: true,
                lines: vec![l],
            })
        };
        let base_fp = fp(base.clone());

        let mut text_diff = base.clone();
        text_diff.text = "Fold the signal".into();
        assert_ne!(base_fp, fp(text_diff));

        let mut agent_diff = base.clone();
        agent_diff.agent = Some("v2".into());
        assert_ne!(base_fp, fp(agent_diff));

        let mut bg_diff = base.clone();
        bg_diff.words[0].background = true;
        assert_ne!(base_fp, fp(bg_diff));

        let mut timing_diff = base.clone();
        timing_diff.words[0].end_ms += 50;
        assert_ne!(base_fp, fp(timing_diff));

        let mut word_diff = base;
        word_diff.words[0].text = "Cold ".into();
        assert_ne!(base_fp, fp(word_diff));
    }

    #[test]
    fn drawer_lyrics_anchor_caps_for_short_miniplayer_drawer() {
        let lines: Vec<LyricLine> = (0..12)
            .map(|i| LyricLine {
                start_ms: i * 3000,
                end_ms: i * 3000 + 2500,
                text: format!("Short lyric line {i}"),
                agent: None,
                words: Vec::new(),
            })
            .collect();
        let ly = Lyrics {
            synced: true,
            lines,
        };
        let tall = drawer_scroll_y(&ly, 260.0, 500.0, 4, Default::default());
        let short = drawer_scroll_y(&ly, 260.0, 180.0, 4, Default::default());
        // With height=180 (0.35*180=63 < 96), active line anchors higher so scroll_y is larger.
        assert!(
            short > tall + 25.0,
            "expected short drawer scroll_y ({short}) > tall ({tall}) due to capped anchor"
        );
    }

    /// SF Pro spaces its letters by the size they have on the screen, which measuring cannot see.
    #[test]
    fn lyrics_are_drawn_as_wide_as_they_are_measured_on_any_screen() {
        const LINE: &str = "Everybody gettin' loose, everybody gettin' loose";
        theme::add_bundled_fonts();
        for size in [18.0, 32.0, 60.0] {
            let style = theme::LyricsFont::Sans.style(size);
            let measured = rune::text::advance(LINE, style);
            for scale in [1.0, 1.25, 1.667, 2.0] {
                let view = |style: &rune::TextStyle, _: &mut rune::Cx<rune::TextStyle>| {
                    row().child(text(LINE).key("line").font(*style))
                };
                let env = rune::Env {
                    scale,
                    ..Default::default()
                };
                let mut rt = rune::Runtime::new(style, view, (4000.0, 500.0), env);
                rt.frame(0.0);
                let drawn = rt.presented("line").unwrap().0[2];
                assert!(
                    (drawn - measured).abs() < 0.1,
                    "{drawn}, not {measured}, at {scale}"
                );
            }
        }
    }
}
