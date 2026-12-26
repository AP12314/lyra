//! Lyra's own window buttons on Linux, in place of Rune's round grey ones: three lights as on macOS
//! at the leading edge, or Breeze's buttons at the trailing edge on KDE Plasma.
//!
//! Breeze's are drawn as Breeze draws them (`kdecoration/breezebutton.cpp`): bare symbols on its
//! 18-point grid, a circle under the pointer filled with the text colour (light red for close)
//! with the symbol in the background colour, darker while pressed. The symbols are stroked as
//! heavily as Lyra's own icons, and the row mirrors the back/forward capsule across the window:
//! the close symbol's centre is as far from the right edge as the back arrow's is from the left,
//! the buttons are as far apart, and they share the capsule's centre line. Breeze's two
//! chevrons sit half a point off centre, one down and one up; here both are centred on it.

use rune::{Anim, Color, Curve, El, Icon, Spring, Tx, el, icon, row};

use crate::app::Lyra;
use crate::theme::{self, Theme};

use super::kit::{ChildOpt, Tint, glass};
use super::{INSET, TOP};

/// One button's cell, a back/forward segment's size: its symbol's centre is the cell's.
const CELL: f32 = 36.0;
/// The cells' height and the backdrop capsule's: the back/forward capsule's.
const H: f32 = 34.0;
/// The circle under the pointer.
const CIRCLE: f32 = 24.0;
/// The symbol's box: Breeze's 18-point grid drawn at the size of Lyra's 15-point icons.
const SYMBOL: f32 = 16.0;

/// The centre line of the window's top bar: the back/forward capsule's.
pub const BAR_CENTRE: f32 = INSET + H / 2.0;

/// Breeze's buttons, in their default order on the titlebar's right. Rune reads KWin's button
/// layout only for its own buttons, so a custom layout in `kwinrc` isn't followed here.
const BUTTONS: [CaptionButton; 3] = [
    CaptionButton::Minimize,
    CaptionButton::Maximize,
    CaptionButton::Close,
];

/// A light, the cell that takes its clicks, and where the first cell starts.
/// The first light is as far from the window's side as from its top, so it follows the sidebar's
/// round corner.
const LIGHT: f32 = 14.0;
const LIGHT_CELL: f32 = 24.0;
const LIGHTS_X: f32 = BAR_CENTRE - LIGHT_CELL / 2.0;

/// `#da4453`, Breeze's negative text: the close button's red.
const RED: u32 = 0xDA44_53FF;
/// `RED.lighter()`, under the pointer in an active window.
const RED_LIGHT: u32 = 0xFF98_A2FF;
/// `RED.darker()`, pressed.
const RED_DARK: u32 = 0x6D22_29FF;

/// What the buttons sit over, which decides where they line up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// The window's top bar: on the back/forward capsule's centre line, the
    /// capsule's backdrop 10 from the window's edge, the close symbol's centre 28 from it.
    TopBar,
    /// Full-screen Now Playing: on its top bar's centre line, mirroring its 34-point close
    /// button at the 22-point side margin.
    NowPlaying,
}

impl Place {
    fn centre_y(self) -> f32 {
        match self {
            Place::TopBar => BAR_CENTRE,
            Place::NowPlaying => (TOP + 6.0) / 2.0,
        }
    }

    /// From the window's trailing edge to the close symbol's centre.
    fn close_centre(self) -> f32 {
        match self {
            Place::TopBar => INSET + 18.0,
            Place::NowPlaying => 22.0 + 17.0,
        }
    }

    /// From the window's trailing edge to the row of cells.
    fn edge(self) -> f32 {
        self.close_centre() - CELL / 2.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptionButton {
    Minimize,
    Maximize,
    Close,
}

macro_rules! breeze_symbol {
    ($name:ident, $id:literal, $body:literal) => {
        static $name: Icon = Icon {
            name: $id,
            view: 18.0,
            body: concat!(
                r#"<g fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" "#,
                $body,
                "</g>"
            ),
        };
    };
}

macro_rules! light_symbol {
    ($name:ident, $id:literal, $body:literal) => {
        static $name: Icon = Icon {
            name: $id,
            view: 14.0,
            body: $body,
        };
    };
}

light_symbol!(
    LIGHT_CLOSE,
    "light-close",
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M4.9 4.9L9.1 9.1M9.1 4.9L4.9 9.1"/>"#
);
light_symbol!(
    LIGHT_MINIMIZE,
    "light-minimize",
    r#"<path fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" d="M4 7H10"/>"#
);
light_symbol!(
    LIGHT_ZOOM,
    "light-zoom",
    r#"<path fill="currentColor" d="M5.5 4H9.2Q10 4 10 4.8V8.5ZM4 5.5V9.2Q4 10 4.8 10H8.5Z"/>"#
);
light_symbol!(
    LIGHT_RESTORE,
    "light-restore",
    r#"<path fill="currentColor" d="M7 2.5V6.2Q7 7 7.8 7H11.5ZM2.5 7H6.2Q7 7 7 7.8V11.5Z"/>"#
);

breeze_symbol!(
    MINIMIZE,
    "breeze-minimize",
    r#"stroke-linejoin="miter"><polyline points="4,6.5 9,11.5 14,6.5"/>"#
);
breeze_symbol!(
    MAXIMIZE,
    "breeze-maximize",
    r#"stroke-linejoin="miter"><polyline points="4,11.5 9,6.5 14,11.5"/>"#
);
breeze_symbol!(
    RESTORE,
    "breeze-restore",
    r#"stroke-linejoin="round"><polygon points="4,9 9,4 14,9 9,14"/>"#
);
breeze_symbol!(
    CLOSE,
    "breeze-close",
    r#"stroke-linejoin="miter"><path d="M5 5L13 13M13 5L5 13"/>"#
);

/// The Breeze buttons to show, in order: as Rune does with its own, minimize and maximize are
/// left out when the window manager says the window can't do them. Close always shows.
pub fn shown(actions: rune::WindowActions) -> Vec<CaptionButton> {
    BUTTONS
        .into_iter()
        .filter(|b| match b {
            CaptionButton::Minimize => actions.minimize != Some(false),
            CaptionButton::Maximize => actions.maximize != Some(false),
            CaptionButton::Close => true,
        })
        .collect()
}

/// Points `n` buttons take from the window's trailing edge at `place`, for `chrome_trail`.
pub fn width(place: Place, n: usize) -> f32 {
    place.edge() + CELL * n as f32
}

/// The row of `shown` buttons pinned to the window's top-right corner, lined up for `place`. In
/// the top bar, with `backdrop`, a glass capsule fades in behind them as the page scrolls content
/// under it, the back/forward capsule's mirror image, so they stay legible over artwork.
pub fn buttons(
    s: &Lyra,
    place: Place,
    shown: &[CaptionButton],
    maximized: bool,
    backdrop: bool,
    t: Theme,
) -> El {
    let cells: Vec<El> = shown.iter().map(|&b| button(s, b, maximized, t)).collect();
    let w = CELL * shown.len() as f32;
    let mut e = el()
        .key("breeze-caption")
        .pin(
            None,
            Some(place.centre_y() - H / 2.0),
            Some(place.edge()),
            None,
        )
        .size(w, H)
        .role("group")
        .label("Window controls")
        // Between the circles the bar still moves the window.
        .window_drag();
    if place == Place::TopBar && backdrop {
        e = e.child(scroll_glass(
            s,
            el().pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
            t,
        ));
    }
    e.child(
        row()
            .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
            .children(cells),
    )
}

/// `e` as the capsule behind window buttons: the back/forward capsule's glass, faded in as the
/// page scrolls content under the top bar and out as it returns to the top. The spring rounds
/// off a wheel's jumps.
fn scroll_glass(s: &Lyra, e: El, t: Theme) -> El {
    glass(
        e.key("caption-backdrop").a11y_hidden(),
        H / 2.0,
        Tint::Button,
        t,
    )
    .live_opacity(s.scroll_shade.smooth_with(SHADE_MOTION))
}

/// The scroll over which the buttons' backdrop fades in, in points.
const SHADE_RAMP: f32 = 24.0;
const SHADE_MOTION: Anim = Anim::new(Curve::Spring(Spring::new(0.2, 0.0)));

/// A page scroller's offset observer: it drives `Lyra::scroll_shade`, the buttons' backdrop,
/// from 0 at the top to 1 once `SHADE_RAMP` points have scrolled under the top bar. It runs
/// when a page's scroller is first laid out too, so a new page starts from its own offset.
pub fn follow_scroll(s: &Lyra) -> impl Fn(rune::ScrollPos) + 'static {
    let shade = s.scroll_shade.clone();
    move |at| {
        shade.set((at.offset[1] / SHADE_RAMP).clamp(0.0, 1.0));
    }
}

/// Points `n` lights take from the window's leading edge.
pub fn lights_width(n: usize) -> f32 {
    LIGHTS_X + LIGHT_CELL * n as f32
}

/// macOS's lights for the `shown` buttons, in the window's top leading corner. They are grey in a
/// window that is not in front, and the one under the pointer shows its symbol.
pub fn lights(s: &Lyra, place: Place, shown: &[CaptionButton], maximized: bool, t: Theme) -> El {
    let light = |b: CaptionButton| {
        let (key, dark, bright, symbol) = match b {
            CaptionButton::Close => ("light-close", 0xE9524A, 0xFE6254, &LIGHT_CLOSE),
            CaptionButton::Minimize => ("light-minimize", 0xF1AE1B, 0xFDC92D, &LIGHT_MINIMIZE),
            CaptionButton::Maximize if maximized => {
                ("light-zoom", 0x59C837, 0x28D33F, &LIGHT_RESTORE)
            }
            CaptionButton::Maximize => ("light-zoom", 0x59C837, 0x28D33F, &LIGHT_ZOOM),
        };
        let rgb: u32 = match (s.window_focused, t.dark) {
            (true, true) => dark,
            (true, false) => bright,
            (false, true) => 0x5D5D5D,
            (false, false) => 0xCECECE,
        };
        // Symbols are half as bright as their light.
        let ink = Color::srgb((rgb >> 1) & 0x7F7F7F);
        let dot = el()
            .size(LIGHT, LIGHT)
            .radius(LIGHT / 2.0)
            .fill(Color::srgb(rgb))
            .child_opt((s.caption_hover == Some(b)).then(|| icon(symbol, LIGHT).color(ink)));
        wired(row().key(key).size(LIGHT_CELL, H).center(), b, maximized)
            .press_brightness(0.8)
            .child(dot)
    };
    let order = [
        CaptionButton::Close,
        CaptionButton::Minimize,
        CaptionButton::Maximize,
    ];
    row()
        .key("lights")
        .pin(Some(LIGHTS_X), Some(place.centre_y() - H / 2.0), None, None)
        .role("group")
        .label("Window controls")
        .children(order.into_iter().filter(|b| shown.contains(b)).map(light))
}

/// `e` as the window button `b`.
fn wired(e: El, b: CaptionButton, maximized: bool) -> El {
    e.role("button")
        .label(match b {
            CaptionButton::Minimize => "Minimize",
            CaptionButton::Maximize if maximized => "Restore",
            CaptionButton::Maximize => "Maximize",
            CaptionButton::Close => "Close",
        })
        .focusable(false)
        .on_hover_change(move |s: &mut Lyra, on: bool, _: &mut Tx| {
            if on {
                s.caption_hover = Some(b);
            } else if s.caption_hover == Some(b) {
                s.caption_hover = None;
            }
        })
        .on_press(move |s: &mut Lyra, tx: &mut Tx| {
            s.caption_hover = None;
            match b {
                CaptionButton::Minimize => tx.minimize(),
                CaptionButton::Maximize => tx.toggle_maximized(),
                CaptionButton::Close => tx.close_window(),
            }
        })
}

fn button(s: &Lyra, b: CaptionButton, maximized: bool, t: Theme) -> El {
    let hovered = s.caption_hover == Some(b);
    // An inactive window's symbols dim, as Breeze's do.
    let fg = if s.window_focused { t.text } else { t.text3 };
    let (fill, pressed) = match b {
        CaptionButton::Close => (
            Color::srgba(if s.window_focused { RED_LIGHT } else { RED }),
            Color::srgba(RED_DARK),
        ),
        _ => (fg, t.bg.mix(fg, 0.3)),
    };
    let (key, symbol) = match b {
        CaptionButton::Minimize => ("breeze-minimize", &MINIMIZE),
        CaptionButton::Maximize if maximized => ("breeze-maximize", &RESTORE),
        CaptionButton::Maximize => ("breeze-maximize", &MAXIMIZE),
        CaptionButton::Close => ("breeze-close", &CLOSE),
    };
    let circle = wired(el().key(key).size(CIRCLE, CIRCLE), b, maximized)
        .radius(CIRCLE / 2.0)
        .center()
        .fill(if hovered { fill } else { Color::TRANSPARENT })
        .press_fill(pressed)
        .motion(theme::SNAP)
        .child(icon(symbol, SYMBOL).color(if hovered { t.bg } else { fg }));
    row().size(CELL, H).center().child(circle)
}
