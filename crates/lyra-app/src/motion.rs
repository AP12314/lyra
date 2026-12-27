//! Moving covers, as in Apple Music: the short silent film Apple keeps for some albums, over the
//! still cover. The whole film is kept on disk, so playing it again and again needs no network.

use std::fs::OpenOptions;
use std::ops::Range;
use std::path::Path;
use std::sync::OnceLock;
use std::time::{Duration, SystemTime};

use lyra_core::{Artwork, Track};
use rune::Player;

use crate::app::Lyra;
use crate::art;
use crate::backend::Backend;

/// Covers whose film is remembered.
const CAP: usize = 4;
const MAX_LIST: u64 = 1024 * 1024;
const MAX_FILM: u64 = 128 * 1024 * 1024;
/// Some 60 covers in 4K, or 400 in 1080p.
const DISK_MAX: u64 = 2 * 1024 * 1024 * 1024;

/// The films by cover, the last one asked for at the end. `None` while one loads, and for a cover
/// that has none.
#[derive(Default)]
pub struct Films(Vec<(String, Option<Player>)>);

impl Films {
    pub fn get(&self, art: &Artwork) -> Option<Option<&Player>> {
        let (_, film) = self.0.iter().find(|(key, _)| *key == art.url_template)?;
        Some(film.as_ref())
    }

    /// The film over the cover of `song`.
    pub fn of(&self, song: &Track) -> Option<&Player> {
        self.get(song.artwork.as_ref()?)?
    }

    /// Whether the film of `art` has moved long enough to have come in over the still cover.
    pub fn moving(&self, art: &Artwork) -> bool {
        (self.get(art).flatten()).is_some_and(|film| film.time() > 1.0)
    }

    /// Films move only while someone is at the window.
    pub fn play(&self, on: bool) {
        for film in self.0.iter().filter_map(|(_, film)| film.as_ref()) {
            if on { film.play() } else { film.pause() }
        }
    }
}

impl Lyra {
    /// Loads the film of the album `song` is on, whose cover is `art`.
    pub fn want_film(&mut self, art: &Artwork, song: &str) {
        let side = self.motion_cover;
        if side == 0 || lyra_core::is_library_song_id(song) || self.films.get(art).is_some() {
            return;
        }
        if self.films.0.len() == CAP {
            self.films.0.remove(0);
        }
        let key = art.url_template.clone();
        self.films.0.push((key.clone(), None));
        let (cover, song, offline) = (key.clone(), song.to_owned(), self.offline_mode);
        self.spawn(
            "moving cover",
            move |be| {
                let dir = art::disk_cache_dir()?.with_file_name("motion");
                let path = dir.join(art::disk_cache_filename(&cover, side));
                (kept(&path) || !offline && fetch(be, &song, side, &path).is_some()).then_some(path)
            },
            move |s, path| {
                let slot = s.films.0.iter_mut().find(|(k, _)| *k == key);
                let (Some(slot), Some(path), true) = (slot, path, s.motion_cover == side) else {
                    return false;
                };
                let film = Player::video_only(path);
                film.set_looping(true);
                if s.window_focused {
                    film.play();
                }
                slot.1 = Some(film);
                true
            },
        );
    }

    /// `side` is the most pixels a side a moving cover may have; 0 turns them off.
    pub fn set_motion_cover(&mut self, side: u32) {
        self.motion_cover = side;
        self.films = Films::default();
        self.save_soon();
    }
}

/// Whether the film is on disk. That makes it the last one to go when new ones need room.
fn kept(path: &Path) -> bool {
    (OpenOptions::new().write(true).open(path))
        .is_ok_and(|file| file.set_modified(SystemTime::now()).is_ok())
}

/// Puts the film on disk. Blocking: call it on a worker.
fn fetch(be: &Backend, song: &str, side: u32, path: &Path) -> Option<()> {
    let master = be.catalog.motion_cover(song).ok()??;
    let text = |url: &str| String::from_utf8(get(url, MAX_LIST)?).ok();
    let list = art::resolve_redirect(&master, pick(&text(&master)?, side)?)?;
    let parts = text(&list)?;
    let mut film = get(&art::resolve_redirect(&list, file(&parts)?)?, MAX_FILM)?;
    stand_alone(&mut film, &parts);
    lyra_core::files::write_private_cache(path, &film).ok()?;
    art::prune_disk_cache_dir(path.parent()?, DISK_MAX);
    Some(())
}

fn get(url: &str, limit: u64) -> Option<Vec<u8>> {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    let agent = AGENT.get_or_init(|| art::build_agent(true, Duration::from_secs(120)));
    art::fetch_http_bytes(agent, url, limit, from_apple)
}

fn from_apple(url: &str) -> bool {
    art::is_safe_https_url(url)
        && url
            .parse::<ureq::http::Uri>()
            .is_ok_and(|uri| uri.host().is_some_and(|host| host.ends_with(".apple.com")))
}

/// The stream for `side` pixels: the sharpest up to that, or else the smallest. Of those, H.264
/// where there is any, as more computers can play it, at the middle one of its bit rates.
fn pick(master: &str, side: u32) -> Option<&str> {
    let mut streams = Vec::new();
    let mut lines = master.lines();
    while let Some(line) = lines.next() {
        let Some(info) = line.strip_prefix("#EXT-X-STREAM-INF:") else {
            continue;
        };
        let uri = lines.next()?;
        // HDR colours look washed out in a window without it.
        if info.contains("VIDEO-RANGE=PQ") || info.contains("VIDEO-RANGE=HLG") {
            continue;
        }
        let field = |name| info.split(',').find_map(|f| f.strip_prefix(name));
        let size = field("RESOLUTION=").and_then(|r| r.split_once('x')?.0.parse::<u32>().ok());
        let rate = field("AVERAGE-BANDWIDTH=").and_then(|r| r.parse::<u64>().ok());
        if let Some(size) = size {
            streams.push((size, info.contains("\"avc1"), rate, uri));
        }
    }
    let sizes = || streams.iter().map(|s| s.0);
    let size = sizes().filter(|s| *s <= side).max().or(sizes().min())?;
    let h264 = streams.iter().any(|s| s.0 == size && s.1);
    streams.retain(|s| s.0 == size && s.1 == h264);
    streams.sort_unstable_by_key(|s| s.2);
    Some(streams[(streams.len() - 1) / 2].3)
}

/// Makes a stream's file play on its own. The clock of Apple's films starts at 10 s, and a player
/// would show the first picture that long each time round, so this moves every part (a `moof` box,
/// with its time in `tfdt`) to 0. How long the film is stands only in `list`, so it is put in `mvhd`.
fn stand_alone(film: &mut [u8], list: &str) {
    let secs = (list.lines())
        .filter_map(|l| {
            l.strip_prefix("#EXTINF:")?
                .split(',')
                .next()?
                .parse::<f64>()
                .ok()
        })
        .sum::<f64>();
    let mut start = None;
    let mut at = 0;
    while let Some(&[a, b, c, d, ref kind @ ..]) = film.get(at..at + 8) {
        let len = u32::from_be_bytes([a, b, c, d]) as usize;
        let (moof, moov) = (kind == b"moof", kind == b"moov");
        let Some(part) = film.get_mut(at..at + len).filter(|part| part.len() >= 8) else {
            return;
        };
        let number = |bytes: &[u8]| bytes.iter().fold(0, |n, b| n << 8 | u64::from(*b));
        if moov && let Some([scale @ .., a, b, c, d]) = field(part, b"mvhd\0", 16..24) {
            let long = (secs * number(scale) as f64) as u32;
            [*a, *b, *c, *d] = long.to_be_bytes();
        }
        if moof && let Some(time) = field(part, b"tfdt\x01", 8..16) {
            let old = number(time);
            let new = old.saturating_sub(*start.get_or_insert(old));
            time.copy_from_slice(&new.to_be_bytes());
        }
        at += len;
    }
}

/// The `bytes` of `part` counted from where `name` is.
fn field<'a>(part: &'a mut [u8], name: &[u8], bytes: Range<usize>) -> Option<&'a mut [u8]> {
    let i = part.windows(name.len()).position(|w| w == name)?;
    part[i..].get_mut(bytes)
}

/// The one file all parts of a stream are in.
fn file(list: &str) -> Option<&str> {
    let map = list
        .lines()
        .find_map(|l| l.strip_prefix("#EXT-X-MAP:URI=\""))?;
    let uri = &map[..map.find('"')?];
    list.lines()
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .all(|part| part == uri)
        .then_some(uri)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MASTER: &str = "#EXTM3U\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=754,BANDWIDTH=9,CODECS=\"avc1.64001f\",RESOLUTION=486x486,VIDEO-RANGE=SDR\n486.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=9856,CODECS=\"avc1.640020\",RESOLUTION=1080x1080\n1080-high.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=3769,CODECS=\"avc1.640020\",RESOLUTION=1080x1080\n1080-low.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=5018,CODECS=\"avc1.640020\",RESOLUTION=1080x1080\n1080-mid.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=2827,CODECS=\"hvc1.2.20000000.L123.B0\",RESOLUTION=1080x1080\n1080-hevc.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=7035,CODECS=\"hvc1.2.20000000.H150.B0\",RESOLUTION=2160x2160\n2160.m3u8\n\
        #EXT-X-STREAM-INF:AVERAGE-BANDWIDTH=7035,CODECS=\"hvc1.2\",RESOLUTION=2160x2160,VIDEO-RANGE=PQ\nhdr.m3u8\n";

    #[test]
    fn a_film_is_as_sharp_as_the_setting_allows() {
        for (side, uri) in [
            (2160, "2160.m3u8"),
            (1080, "1080-mid.m3u8"),
            (768, "486.m3u8"),
            (100, "486.m3u8"),
        ] {
            assert_eq!(pick(MASTER, side), Some(uri), "{side}");
        }
        assert_eq!(pick("#EXTM3U\n", 1080), None);
    }

    #[test]
    fn a_film_in_several_files_is_left_out() {
        let list = |last: &str| {
            format!(
                "#EXTM3U\n#EXT-X-MAP:URI=\"a.mp4\",BYTERANGE=\"897@0\"\n#EXTINF:2.7,\t\n\
                 #EXT-X-BYTERANGE:5@897\na.mp4\n#EXTINF:2.7,\t\n{last}\n#EXT-X-ENDLIST\n"
            )
        };
        assert_eq!(file(&list("a.mp4")), Some("a.mp4"));
        assert_eq!(file(&list("b.mp4")), None);
    }

    #[test]
    fn a_film_starts_at_once_and_knows_its_end() {
        let part = |kind: &[u8], body: &[u8]| {
            [&(body.len() as u32 + 8).to_be_bytes(), kind, body].concat()
        };
        let film = |long: u32, times: [u64; 2]| {
            let head = [b"mvhd\0\0\0\0........\0\0\0\x1e", &long.to_be_bytes()[..]].concat();
            let [a, b] = times.map(|t| {
                part(
                    b"moof",
                    &[b"\0\0\0\x14tfdt\x01\0\0\0", &t.to_be_bytes()[..]].concat(),
                )
            });
            [
                part(b"moov", &head),
                a,
                part(b"mdat", b"x"),
                b,
                b"cut".to_vec(),
            ]
            .concat()
        };
        let mut moved = film(0, [300, 385]);
        stand_alone(&mut moved, "#EXTINF:2.8,\t\na.mp4\n#EXTINF:1.2,\t\na.mp4\n");
        assert_eq!(moved, film(120, [0, 85]));
        // Not a film at all.
        stand_alone(&mut [0; 9], "");
    }

    #[test]
    fn a_film_on_disk_is_found_and_goes_last() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("film.img");
        assert!(!kept(&path) && !path.exists());
        let file = std::fs::File::create(&path).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH).unwrap();
        assert!(kept(&path));
        assert!(path.metadata().unwrap().modified().unwrap() > SystemTime::UNIX_EPOCH);
    }

    #[test]
    fn films_come_from_apple_only() {
        assert!(from_apple("https://mvod.itunes.apple.com/a/b.m3u8"));
        for url in [
            "http://mvod.itunes.apple.com/a",
            "https://apple.com.example.org/a",
            "https://notapple.com/a",
            "file:///etc/passwd",
        ] {
            assert!(!from_apple(url), "{url}");
        }
    }
}
