// Kitty graphics protocol (Kitty, Ghostty, WezTerm): an RGBA image is sent zlib-compressed
// and placed under the text layer (z=-1), so ratatui text stays on top of it.
use std::io::{self, Write};

use base64::{engine::general_purpose::STANDARD, Engine};
use flate2::{write::ZlibEncoder, Compression};
use ratatui::layout::Rect;

const CHUNK: usize = 4096;

pub const DELETE_ALL: &str = "\x1b_Ga=d,d=A,q=2\x1b\\";

/// True when the environment points at a terminal that speaks the Kitty graphics protocol.
pub fn supported() -> bool {
    let term = std::env::var("TERM").unwrap_or_default();
    let prog = std::env::var("TERM_PROGRAM")
        .unwrap_or_default()
        .to_lowercase();
    std::env::var_os("KITTY_WINDOW_ID").is_some()
        || term.contains("kitty")
        || term.contains("ghostty")
        || prog == "ghostty"
        || prog == "wezterm"
}

/// Cell size in physical pixels, falling back to 8x16 when the terminal does not report pixels.
pub fn cell_px() -> (f64, f64) {
    match crossterm::terminal::window_size() {
        Ok(ws) if ws.width > 0 && ws.height > 0 && ws.columns > 0 && ws.rows > 0 => (
            ws.width as f64 / ws.columns as f64,
            ws.height as f64 / ws.rows as f64,
        ),
        _ => (8.0, 16.0),
    }
}

/// Kitty graphics escape sequence: transmit + place an RGBA image (zlib, base64, ≤4096-byte chunks)
/// scaled to `cols`×`rows` cells, under the text layer, without moving the cursor or replying.
pub fn encode(rgba: &[u8], w: u32, h: u32, id: u32, cols: u16, rows: u16) -> Vec<u8> {
    let mut z = ZlibEncoder::new(Vec::new(), Compression::fast());
    z.write_all(rgba).unwrap();
    let b64 = STANDARD.encode(z.finish().unwrap());
    let chunks: Vec<&[u8]> = b64.as_bytes().chunks(CHUNK).collect();
    let mut out = Vec::with_capacity(b64.len() + chunks.len() * 32 + 128);
    for (i, c) in chunks.iter().enumerate() {
        let more = u8::from(i + 1 < chunks.len());
        if i == 0 {
            write!(out, "\x1b_Ga=T,f=32,o=z,s={w},v={h},i={id},p=1,c={cols},r={rows},z=-1,C=1,q=2,m={more};").unwrap();
        } else {
            write!(out, "\x1b_Gm={more},q=2;").unwrap();
        }
        out.extend_from_slice(c);
        out.extend_from_slice(b"\x1b\\");
    }
    out
}

/// Wraps the current panic hook so a panic first removes every image from the screen.
pub fn install_panic_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut o = io::stdout();
        let _ = o.write_all(DELETE_ALL.as_bytes());
        let _ = o.flush();
        prev(info);
    }));
}

/// Shows images double-buffered across ids 1 and 2: the new image is placed before the
/// old one is deleted, so the screen never flashes empty between frames.
pub struct Presenter {
    next: u32,
    shown: Option<u32>,
    last_rect: Option<Rect>,
}

impl Presenter {
    pub fn new() -> Self {
        Presenter {
            next: 1,
            shown: None,
            last_rect: None,
        }
    }

    /// Places `rgba` (`w`×`h` px) over `rect` and deletes the previous image.
    /// A changed `rect` first clears every image, since the old placement would stay behind.
    pub fn show(
        &mut self,
        out: &mut impl Write,
        rect: Rect,
        rgba: &[u8],
        w: u32,
        h: u32,
    ) -> io::Result<()> {
        if self.last_rect != Some(rect) {
            self.clear(out)?;
            self.last_rect = Some(rect);
        }
        let id = self.next;
        self.next = 3 - id;
        write!(out, "\x1b[{};{}H", rect.y + 1, rect.x + 1)?;
        out.write_all(&encode(rgba, w, h, id, rect.width, rect.height))?;
        if let Some(old) = self.shown.replace(id) {
            write!(out, "\x1b_Ga=d,d=I,i={old},q=2\x1b\\")?;
        }
        out.flush()
    }

    /// Deletes every image and forgets the current one.
    pub fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
        self.shown = None;
        out.write_all(DELETE_ALL.as_bytes())?;
        out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commands(bytes: &[u8]) -> Vec<(String, usize)> {
        let s = String::from_utf8(bytes.to_vec()).unwrap();
        s.split("\x1b_G")
            .filter(|c| !c.is_empty())
            .map(|c| {
                let body = c.strip_suffix("\x1b\\").expect("terminated by ST");
                let (keys, payload) = body.split_once(';').expect("keys;payload");
                (keys.to_string(), payload.len())
            })
            .collect()
    }

    #[test]
    fn encode_chunks_and_keys() {
        let mut rgba = vec![0u8; 300 * 200 * 4];
        let mut x = 12345u32;
        for b in rgba.iter_mut() {
            x ^= x << 13;
            x ^= x >> 17;
            x ^= x << 5;
            *b = x as u8;
        }
        let cmds = commands(&encode(&rgba, 300, 200, 7, 40, 12));
        assert!(cmds.len() > 3, "noise must not compress into one chunk");
        let first = &cmds[0].0;
        for k in [
            "a=T", "f=32", "o=z", "s=300", "v=200", "i=7", "c=40", "r=12", "z=-1", "C=1", "q=2",
            "m=1",
        ] {
            assert!(
                first.split(',').any(|kv| kv == k),
                "first chunk lacks {k}: {first}"
            );
        }
        for (i, (keys, len)) in cmds.iter().enumerate() {
            assert!(*len <= 4096, "chunk {i} has {len} bytes");
            let last = i + 1 == cmds.len();
            assert_eq!(
                keys.split(',').any(|kv| kv == "m=0"),
                last,
                "m flag wrong at chunk {i}"
            );
            assert!(keys.split(',').any(|kv| kv == "q=2"), "chunk {i} lacks q=2");
        }
    }

    const RECT: Rect = Rect {
        x: 2,
        y: 3,
        width: 4,
        height: 2,
    };
    const PX: [u8; 16] = [9; 16];

    fn show(p: &mut Presenter, rect: Rect) -> String {
        let mut out = Vec::new();
        p.show(&mut out, rect, &PX, 2, 2).unwrap();
        String::from_utf8(out).unwrap()
    }

    fn transmits(out: &str, id: u32) -> bool {
        out.split("\x1b_G")
            .filter_map(|c| c.split_once(';'))
            .any(|(keys, _)| {
                keys.split(',').any(|kv| kv == "a=T")
                    && keys.split(',').any(|kv| kv == format!("i={id}"))
            })
    }

    fn deletes(out: &str, id: u32) -> bool {
        out.contains(&format!("\x1b_Ga=d,d=I,i={id},q=2\x1b\\"))
    }

    #[test]
    fn presenter_double_buffers() {
        let mut p = Presenter::new();
        let first = show(&mut p, RECT);
        assert!(
            first.contains("\x1b[4;3H"),
            "cursor not moved to rect: {first:?}"
        );
        assert!(transmits(&first, 1) && !first.contains("d=I"), "{first:?}");

        let second = show(&mut p, RECT);
        assert!(transmits(&second, 2) && deletes(&second, 1), "{second:?}");
        assert!(
            !second.contains(DELETE_ALL),
            "same rect must not clear: {second:?}"
        );

        let third = show(&mut p, RECT);
        assert!(transmits(&third, 1) && deletes(&third, 2), "{third:?}");
    }

    #[test]
    fn presenter_resize_clears_first() {
        let mut p = Presenter::new();
        show(&mut p, RECT);
        let moved = show(&mut p, Rect { width: 5, ..RECT });
        assert!(moved.starts_with(DELETE_ALL), "{moved:?}");
        let header = moved.find("a=T").expect("transmits after clearing");
        assert!(DELETE_ALL.len() <= header, "{moved:?}");
    }

    #[test]
    fn presenter_clear_deletes_all() {
        let mut p = Presenter::new();
        show(&mut p, RECT);
        let mut out = Vec::new();
        p.clear(&mut out).unwrap();
        assert_eq!(out, DELETE_ALL.as_bytes());
        assert!(
            !show(&mut p, RECT).contains("d=I"),
            "nothing left to delete after clear"
        );
    }
}
