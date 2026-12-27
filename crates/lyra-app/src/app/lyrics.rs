//! Synchronised lyric selection, word-fill cadence, and auto-scroll following.

use std::time::Duration;

use lyra_core::Lyrics;
use rune::Tx;

use super::{Load, Lyra, Panel};
use crate::ui::mini::MiniStyle;

/// One automatic scroll in flight. The column already rests on `to`; every line closes the
/// distance on its own spring, a beat after the line above it, as Apple Music moves them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Move {
    pub from: usize,
    pub to: usize,
    at: f64,
}

impl Move {
    /// Stiffness of the critically damped spring, in radians per second.
    const SPRING: f64 = 15.0;
    /// Seconds between one line setting off and the next.
    const STAGGER: f64 = 0.055;
    /// Lines past this many are off screen and set off together.
    const ROWS: usize = 9;
    const SECS: f64 = Self::ROWS as f64 * Self::STAGGER + 0.6;

    /// How much of the way line `i` still has to go: 1 when the move starts, 0 at rest.
    pub fn left(self, i: usize, now: f64) -> f32 {
        // A jump to a distant line moves the column as one.
        let row = if self.from.abs_diff(self.to) > 3 {
            0
        } else {
            i.saturating_sub(self.from.min(self.to)).min(Self::ROWS)
        };
        let t = (now - self.at - row as f64 * Self::STAGGER).max(0.0) * Self::SPRING;
        ((1.0 + t) * (-t).exp()) as f32
    }
}

/// When the column sets off for line `i`: just ahead of its cue, sooner after a long line.
fn sets_off(ly: &Lyrics, i: usize) -> f64 {
    let cue = ly.lines[i].start_ms as f64;
    let before = cue - ly.lines[i - 1].start_ms as f64;
    cue - (before.max(0.0) * 0.36).min(230.0)
}

impl Lyra {
    /// The line the column rests on: the sung one, or the next once it is about to start.
    fn lyric_rest_at(&self, pos: f64) -> Option<usize> {
        let line = self.lyric_line?;
        let ly = self.current_lyrics()?;
        let next = line + 1;
        let early = !self.reduce_motion && next < ly.lines.len() && pos >= sets_off(ly, next);
        Some(if early { next } else { line })
    }

    pub(super) fn update_lyric_moves(&mut self, pos: f64, tx: &mut Tx) -> bool {
        let now = self.clock;
        let before = self.lyric_moves.len();
        let rest = self.lyric_rest_at(pos);
        // The scroller springs back by itself from where a hand left it.
        let by_hand = self.lyric_was_held || self.lyric_hand.held(now);
        let still = by_hand || self.reduce_motion;
        self.lyric_moves
            .retain(|m| !still && now - m.at < Move::SECS);
        let mut changed = self.lyric_moves.len() != before;
        if rest != self.lyric_rest {
            if let (Some(from), Some(to)) = (self.lyric_rest, rest)
                && !by_hand
                && !self.reduce_motion
            {
                self.lyric_moves.push(Move { from, to, at: now });
            }
            self.lyric_rest = rest;
            self.lyric_scroll_pending = true;
            changed = true;
        }
        if !self.lyric_moves.is_empty() {
            tx.wake_after(self.frame_gap());
        }
        changed
    }

    /// How far each move in flight takes the column, given where it rests for each line.
    pub fn lyric_steps(&self, y: impl Fn(usize) -> f32) -> Vec<f32> {
        self.lyric_moves
            .iter()
            .map(|m| y(m.to) - y(m.from))
            .collect()
    }

    /// How far line `i` still is from its place, `steps` being [`Self::lyric_steps`].
    pub fn lyric_offset(&self, i: usize, steps: &[f32]) -> f32 {
        self.lyric_moves
            .iter()
            .zip(steps)
            .map(|(m, step)| step * m.left(i, self.clock))
            .sum()
    }

    /// Forgets where the column was, for a new song or once the lyrics leave the screen.
    pub(super) fn reset_lyric_rest(&mut self) {
        self.lyric_line = None;
        self.lyric_rest = None;
        self.lyric_moves.clear();
    }

    pub fn current_lyrics(&self) -> Option<&Lyrics> {
        self.now
            .as_ref()
            .and_then(|t| self.lyrics.get(&t.id))
            .and_then(Load::ready)
    }

    /// The current song's lyrics are on their way, so it is too early to say it has none.
    pub fn lyrics_loading(&self) -> bool {
        self.now
            .as_ref()
            .and_then(|t| self.lyrics.get(&t.id))
            .is_some_and(|load| matches!(load, Load::Loading))
    }

    pub(super) fn lyrics_on_screen(&self) -> bool {
        if self.mini.active {
            self.mini.panel == Panel::Lyrics
        } else if self.fullscreen {
            self.fs_panel == Panel::Lyrics
        } else {
            self.panel == Panel::Lyrics
        }
    }

    pub fn open_fullscreen(&mut self) {
        self.fullscreen = true;
        if self.fs_panel == Panel::Lyrics {
            self.lyric_hand.clear();
            self.lyric_scroll_pending = true;
        }
    }

    pub fn toggle_fullscreen(&mut self) -> bool {
        if self.fullscreen {
            self.fullscreen = false;
            true
        } else if self.now.is_some() {
            self.open_fullscreen();
            true
        } else {
            false
        }
    }

    pub fn toggle_lyrics(&mut self, tx: &mut Tx) {
        if self.mini.active {
            self.toggle_mini_panel(Panel::Lyrics, tx);
        } else if self.fullscreen {
            let next = if self.fs_panel == Panel::Lyrics {
                Panel::None
            } else {
                Panel::Lyrics
            };
            self.set_fs_panel(next);
        } else {
            self.sidebar_overlay = false;
            self.panel = if self.panel == Panel::Lyrics {
                Panel::None
            } else {
                Panel::Lyrics
            };
            if self.panel == Panel::Lyrics {
                self.lyric_hand.clear();
                self.lyric_scroll_pending = true;
            }
        }
    }

    pub fn set_fs_panel(&mut self, panel: Panel) {
        self.fs_panel = panel;
        self.lyrics_options_open = false;
        self.font_menu = None;
        if panel == Panel::Lyrics {
            self.lyric_hand.clear();
            self.lyric_scroll_pending = true;
        }
    }

    /// The word-fill clock for the active line and how soon lyrics next need a frame:
    /// display-rate (`Duration::ZERO`, vsync-paced by Rune) while a word-timed line is on screen
    /// and playing, or at exact word/line boundaries otherwise. Pure local clock work: no extra
    /// status polls.
    pub(super) fn lyric_fill(&self, pos: f64, playing: bool) -> (Option<f64>, Option<Duration>) {
        if !self.lyrics_on_screen() {
            return (None, None);
        }
        let next_line_wake = || -> Option<Duration> {
            if !playing {
                return None;
            }
            let ly = self.current_lyrics()?;
            if !ly.synced {
                return None;
            }
            let next_i = self.lyric_line.map_or(0, |i| i + 1);
            let next_start = ly.lines.get(next_i)?.start_ms as f64;
            let wake_at = if !self.reduce_motion && next_i > 0 {
                let start = sets_off(ly, next_i);
                if start > pos { start } else { next_start }
            } else {
                next_start
            };
            let wait_ms = (wake_at - pos).ceil().clamp(0.0, 1000.0) as u64;
            Some(Duration::from_millis(wait_ms))
        };
        let Some(l) = self
            .lyric_line
            .and_then(|i| self.current_lyrics()?.lines.get(i))
            .filter(|l| crate::ui::lyrics::has_words(l))
        else {
            return (None, next_line_wake());
        };
        let next = l.words.iter().find(|w| w.start_ms as f64 > pos);
        if self.reduce_motion {
            // Snap to the end of the last word begun, so whole words light at once.
            let fill = l
                .words
                .iter()
                .rfind(|w| w.start_ms as f64 <= pos)
                .map_or(l.start_ms as f64, |w| w.end_ms as f64);
            let wake = next
                .map(|w| {
                    Duration::from_millis(((w.start_ms as f64 - pos).ceil() as u64).clamp(16, 1000))
                })
                .or_else(next_line_wake);
            return (Some(fill), wake.filter(|_| playing));
        }
        // Once the last word has settled nothing moves, so sleep until the next one.
        let sung = l
            .words
            .iter()
            .any(|w| (w.start_ms as f64..crate::ui::lyrics::settles_at(w)).contains(&pos));
        let wake = match next {
            _ if !playing => None,
            _ if sung => Some(Duration::ZERO),
            Some(w) => Some(Duration::from_millis(
                (w.start_ms as f64 - pos).ceil().clamp(0.0, 1000.0) as u64,
            )),
            None => next_line_wake(),
        };
        (Some(pos), wake)
    }

    /// The fullscreen lyric viewport changed size. Follow once the width is known.
    pub fn note_fs_lyric_box(&mut self, w: f32, h: f32, tx: &mut Tx) {
        if (self.fs_lyric_w - w).abs() < 0.5 && (self.fs_lyric_h - h).abs() < 0.5 {
            tx.live_only();
            return;
        }
        self.fs_lyric_w = w;
        self.fs_lyric_h = h;
        self.lyric_scroll_pending = true;
        self.follow_lyrics(tx);
    }

    /// The lyrics drawer viewport changed size (in logical points). Follow once size is known.
    pub fn note_drawer_lyric_box(&mut self, w: f32, h: f32, tx: &mut Tx) {
        if (self.drawer_lyric_w - w).abs() < 0.5 && (self.drawer_lyric_h - h).abs() < 0.5 {
            tx.live_only();
            return;
        }
        self.drawer_lyric_w = w;
        self.drawer_lyric_h = h;
        self.lyric_scroll_pending = true;
        self.follow_lyrics(tx);
    }

    /// Puts the column on the line it rests on.
    /// A recent hand scroll leaves the request pending instead.
    pub fn follow_lyrics(&mut self, tx: &mut Tx) {
        if self.lyric_hand.held(self.clock) {
            self.lyric_scroll_pending = true;
            return;
        }
        let done = if self.mini.active {
            self.mini.panel != Panel::Lyrics
                || match self.mini.style {
                    MiniStyle::Square => self.follow_fs_lyrics(tx),
                    MiniStyle::Strip => self.follow_drawer_lyrics(tx),
                }
        } else if self.fullscreen {
            self.fs_panel != Panel::Lyrics || self.follow_fs_lyrics(tx)
        } else if self.panel == Panel::Lyrics {
            self.follow_drawer_lyrics(tx)
        } else {
            true
        };
        if done {
            self.lyric_scroll_pending = false;
        }
    }

    fn scroll_lyrics(&self, tx: &mut Tx, key: &str, y: f32) {
        if self.reduce_motion || !self.lyric_moves.is_empty() {
            tx.scroll_to_instant(key, 0.0, y);
        } else {
            tx.scroll_to_with(key, 0.0, y, rune::Spring::new(0.56, 0.0));
        }
    }

    /// False when the fullscreen column has not been measured yet, so the caller keeps pending.
    fn follow_fs_lyrics(&self, tx: &mut Tx) -> bool {
        use crate::ui::lyrics as ly;
        if self.fs_lyric_w < 1.0 || self.fs_lyric_h < 1.0 {
            return false;
        }
        let (Some(i), Some(lyrics)) = (self.lyric_rest, self.current_lyrics()) else {
            return true;
        };
        if !lyrics.synced {
            return true;
        }
        let y = ly::fs_scroll_y(
            lyrics,
            self.fs_lyric_w,
            self.fs_lyric_h,
            i,
            self.lyrics_type(),
        );
        self.scroll_lyrics(tx, ly::FS_SCROLL, y);
        true
    }

    fn follow_drawer_lyrics(&self, tx: &mut Tx) -> bool {
        use crate::ui::lyrics as ly;
        let (Some(i), Some(lyrics)) = (self.lyric_rest, self.current_lyrics()) else {
            return true;
        };
        if !lyrics.synced {
            return true;
        }
        let drawer_w = if self.drawer_lyric_w >= 1.0 {
            self.drawer_lyric_w
        } else if self.mini.active {
            340.0
        } else {
            crate::ui::INSPECTOR_W
        };
        let w = (drawer_w - 2.0 * ly::DRAWER_PAD_X).max(120.0);
        let y = ly::drawer_scroll_y(lyrics, w, self.drawer_lyric_h, i, self.lyrics_type());
        self.scroll_lyrics(tx, "drawer-scroll", y);
        true
    }

    pub(super) fn lyric_index(&self, pos_ms: f64) -> Option<usize> {
        let ly = self.current_lyrics().filter(|l| l.synced)?;
        let lines = &ly.lines;
        if let Some(cur) = self.lyric_line
            && let Some(line) = lines.get(cur)
            && (line.start_ms as f64) <= pos_ms
        {
            if lines
                .get(cur + 1)
                .is_none_or(|next| pos_ms < next.start_ms as f64)
            {
                return Some(cur);
            }
            if lines
                .get(cur + 2)
                .is_none_or(|after| pos_ms < after.start_ms as f64)
            {
                return Some(cur + 1);
            }
        }
        lines
            .partition_point(|l| (l.start_ms as f64) <= pos_ms)
            .checked_sub(1)
    }
}

#[cfg(test)]
mod tests {
    use lyra_core::Track;
    use rune::Tx;

    use super::*;
    use crate::app::{Panel, Saved};
    use crate::backend::Backend;
    use crate::queue::Start;

    fn player() -> Lyra {
        let mut app = Lyra::new(Backend::mock(), Saved::default());
        app.sync = true;
        app
    }

    fn song(id: &str, dur: u64) -> Track {
        Track {
            id: id.into(),
            title: id.into(),
            duration_ms: dur,
            ..Default::default()
        }
    }

    #[test]
    fn lines_follow_one_another_and_none_of_them_jumps() {
        let mut app = player();
        app.play_tracks(vec![song("a", 180_000)], Start::Track(0));
        app.panel = Panel::Lyrics;
        let mut tx = Tx::default();
        let place = |i: usize| i as f32 * 110.0;
        let mut seen: Vec<[f32; 3]> = Vec::new();
        for ms in (3_700..=5_200).step_by(8) {
            app.clock = f64::from(ms) / 1000.0;
            let pos = f64::from(ms);
            app.lyric_line = app.lyric_index(pos);
            app.update_lyric_moves(pos, &mut tx);
            let column = place(app.lyric_rest.unwrap());
            seen.push(
                [0, 1, 2].map(|i| place(i) - column + app.lyric_offset(i, &app.lyric_steps(place))),
            );
        }
        assert_eq!(seen[0], [0.0, 110.0, 220.0]);
        assert_eq!(*seen.last().unwrap(), [-110.0, 0.0, 110.0]);
        for pair in seen.windows(2) {
            for (a, b) in pair[0].iter().zip(pair[1]) {
                assert!((-0.01..8.0).contains(&(a - b)), "a line jumped {}", a - b);
            }
        }
        let halfway = |i: usize| seen.iter().position(|y| y[i] < place(i) - 55.0).unwrap();
        assert!(halfway(0) < halfway(1) && halfway(1) < halfway(2));

        app.reduce_motion = true;
        app.clock += 4.0;
        app.lyric_line = Some(2);
        app.update_lyric_moves(8_100.0, &mut tx);
        assert!(app.lyric_moves.is_empty());
    }

    #[test]
    fn word_animation_follows_seek_pause_and_reduced_motion() {
        let mut app = player();
        app.play_tracks(vec![song("a", 180_000)], Start::Track(0));
        app.panel = Panel::Lyrics;
        app.seek_ms(4_100.0);
        assert_eq!(app.lyric_line, Some(1));
        assert_eq!(app.lyric_fill(4100.0, false), (Some(4100.0), None));
        assert_eq!(app.lyric_fill(4100.0, true).1, Some(Duration::ZERO));
        app.reduce_motion = true;
        let (fill, wake) = app.lyric_fill(4100.0, true);
        assert!(fill.unwrap() > 4100.0);
        assert!(wake.unwrap() > Duration::ZERO);
    }

    #[test]
    fn word_animation_rests_between_words() {
        let mut app = player();
        app.play_tracks(vec![song("a", 180_000)], Start::Track(0));
        app.panel = Panel::Lyrics;
        let word = |text: &str, start_ms, end_ms| lyra_core::LyricWord {
            text: text.into(),
            start_ms,
            end_ms,
            ..Default::default()
        };
        let line = lyra_core::LyricLine {
            start_ms: 1_000,
            end_ms: 3_000,
            text: "One two".into(),
            agent: None,
            words: vec![word("One ", 1_000, 1_400), word("two", 2_000, 2_600)],
        };
        app.lyrics.insert(
            "a".into(),
            Load::Ready(Lyrics {
                synced: true,
                lines: vec![line],
            }),
        );
        app.lyric_line = Some(0);
        let wake = |pos| app.lyric_fill(pos, true).1;
        assert_eq!(wake(1_200.0), Some(Duration::ZERO));
        assert_eq!(wake(1_500.0), Some(Duration::ZERO), "still settling");
        assert_eq!(wake(1_800.0), Some(Duration::from_millis(200)));
        assert_eq!(wake(2_000.0), Some(Duration::ZERO));
        assert_eq!(wake(2_800.0), None, "the last word is lit");
    }

    #[test]
    fn hidden_lyrics_skip_line_commits_and_catch_up_when_opened() {
        let mut app = player();
        app.play_tracks(vec![song("a", 180_000)], Start::Track(0));
        let mut tx = Tx::default();
        assert!(!app.tick(4.1, &mut tx));
        assert_eq!(app.lyric_line, None);
        app.panel = Panel::Lyrics;
        assert!(app.tick(4.1, &mut tx));
        assert_eq!(app.lyric_line, Some(1));
        assert!(app.lyric_fill_ms.is_some());
    }

    #[test]
    fn hand_scroll_defers_lyric_follow_until_it_expires() {
        let mut app = player();
        app.play_tracks(vec![song("a", 180_000)], Start::Track(0));
        app.panel = Panel::Lyrics;
        app.clock = 1.0;
        app.progress.sync(1_000.0, 180_000.0, true, 1.0);
        let mut tx = Tx::default();
        app.tick(1.0, &mut tx);
        assert!(app.lyric_line.is_some());
        assert!(!app.lyric_scroll_pending);
        // The follow above armed the next hand-scroll report; a move clears that.
        app.lyric_hand.note(false, 1.0);
        app.lyric_hand.note(true, 1.0);
        app.progress.sync(13_000.0, 180_000.0, true, 3.0);
        app.tick(3.0, &mut tx);
        assert!(
            app.lyric_scroll_pending,
            "follow ran while the user was scrolling"
        );
        app.tick(7.0, &mut tx);
        assert!(!app.lyric_scroll_pending);
    }
}
