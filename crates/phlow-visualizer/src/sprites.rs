//! Procedural pixel sprites, estate-authored for this trial.
//!
//! Shape: one filmstrip per agent — a horizontal row of frames, one
//! frame per animation tick of the agent's state loop. Cell is
//! 48x64 px (the SoulQuest hero class). Loops: working 10 frames,
//! every other native phase 8 frames (the spec's 8–12 band).
//! Palette: flat shading, ~6 tones per hue family — a skin ramp,
//! a hair ramp and a clothes ramp derived from one per-agent hue,
//! in the SoulQuest/Yusha discipline (few tones, hard edges, no
//! gradients, no anti-aliasing: every pixel is one palette entry).
//!
//! Characters are drawn with rectangles only, so the generator is
//! deterministic: same agent id + phase -> same bytes, always.

use phlow_lanestatus::Phase;

/// Sprite cell width, px.
pub const CELL_W: usize = 48;
/// Sprite cell height, px.
pub const CELL_H: usize = 64;

/// An RGBA pixel buffer, row-major.
#[derive(Debug, Clone, PartialEq)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    /// RGBA, 4 bytes per pixel.
    pub px: Vec<u8>,
}

impl Image {
    pub fn new(w: usize, h: usize) -> Image {
        Image {
            w,
            h,
            px: vec![0; w * h * 4],
        }
    }

    pub fn set(&mut self, x: usize, y: usize, rgba: [u8; 4]) {
        if x < self.w && y < self.h {
            let i = (y * self.w + x) * 4;
            self.px[i..i + 4].copy_from_slice(&rgba);
        }
    }

    pub fn get(&self, x: usize, y: usize) -> [u8; 4] {
        if x < self.w && y < self.h {
            let i = (y * self.w + x) * 4;
            [self.px[i], self.px[i + 1], self.px[i + 2], self.px[i + 3]]
        } else {
            [0, 0, 0, 0]
        }
    }

    pub fn rect(&mut self, x: usize, y: usize, w: usize, h: usize, rgba: [u8; 4]) {
        for yy in y..y.saturating_add(h) {
            for xx in x..x.saturating_add(w) {
                self.set(xx, yy, rgba);
            }
        }
    }

    pub fn blit(&mut self, src: &Image, dx: usize, dy: usize) {
        for y in 0..src.h {
            for x in 0..src.w {
                let p = src.get(x, y);
                if p[3] > 0 {
                    self.set(dx + x, dy + y, p);
                }
            }
        }
    }
}

/// One agent's flat palette: three ramps from one hue family.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    pub skin: [[u8; 4]; 3],
    pub hair: [[u8; 4]; 5],
    pub clothes: [[u8; 4]; 5],
    pub dark: [u8; 4],
    pub accent: [u8; 4],
}

const fn rgb(r: u8, g: u8, b: u8) -> [u8; 4] {
    [r, g, b, 255]
}

/// The eight estate trial palettes (flat, warm-leaning, in the
/// reference titles' discipline). Index is a hash of the agent id.
const PALETTES: [Palette; 8] = [
    // ember red
    Palette {
        skin: [rgb(246, 205, 168), rgb(232, 172, 128), rgb(198, 132, 90)],
        hair: [
            rgb(122, 44, 34),
            rgb(156, 58, 44),
            rgb(188, 76, 58),
            rgb(214, 102, 80),
            rgb(96, 34, 28),
        ],
        clothes: [
            rgb(140, 40, 36),
            rgb(168, 52, 46),
            rgb(196, 68, 58),
            rgb(224, 96, 80),
            rgb(110, 30, 28),
        ],
        dark: rgb(38, 24, 22),
        accent: rgb(255, 196, 64),
    },
    // moss green
    Palette {
        skin: [rgb(246, 205, 168), rgb(232, 172, 128), rgb(198, 132, 90)],
        hair: [
            rgb(52, 74, 40),
            rgb(70, 98, 54),
            rgb(90, 124, 70),
            rgb(114, 152, 92),
            rgb(40, 58, 30),
        ],
        clothes: [
            rgb(58, 96, 52),
            rgb(76, 122, 66),
            rgb(98, 150, 84),
            rgb(126, 180, 106),
            rgb(44, 74, 40),
        ],
        dark: rgb(26, 32, 22),
        accent: rgb(255, 220, 96),
    },
    // deep blue
    Palette {
        skin: [rgb(240, 198, 158), rgb(226, 164, 118), rgb(192, 124, 82)],
        hair: [
            rgb(34, 44, 92),
            rgb(46, 60, 122),
            rgb(60, 80, 156),
            rgb(80, 106, 192),
            rgb(26, 34, 70),
        ],
        clothes: [
            rgb(40, 58, 130),
            rgb(54, 76, 162),
            rgb(72, 100, 196),
            rgb(96, 128, 224),
            rgb(30, 44, 100),
        ],
        dark: rgb(20, 22, 38),
        accent: rgb(120, 220, 255),
    },
    // plum
    Palette {
        skin: [rgb(246, 205, 168), rgb(232, 172, 128), rgb(198, 132, 90)],
        hair: [
            rgb(84, 40, 96),
            rgb(110, 54, 124),
            rgb(138, 70, 154),
            rgb(168, 92, 184),
            rgb(64, 30, 74),
        ],
        clothes: [
            rgb(96, 48, 116),
            rgb(122, 62, 144),
            rgb(150, 80, 174),
            rgb(182, 104, 204),
            rgb(74, 36, 90),
        ],
        dark: rgb(32, 20, 38),
        accent: rgb(255, 160, 220),
    },
    // ochre
    Palette {
        skin: [rgb(240, 198, 158), rgb(226, 164, 118), rgb(192, 124, 82)],
        hair: [
            rgb(122, 82, 30),
            rgb(156, 108, 40),
            rgb(188, 136, 54),
            rgb(216, 168, 76),
            rgb(96, 62, 22),
        ],
        clothes: [
            rgb(150, 104, 34),
            rgb(182, 130, 44),
            rgb(210, 160, 60),
            rgb(232, 192, 88),
            rgb(118, 80, 26),
        ],
        dark: rgb(38, 28, 16),
        accent: rgb(255, 240, 160),
    },
    // teal
    Palette {
        skin: [rgb(246, 205, 168), rgb(232, 172, 128), rgb(198, 132, 90)],
        hair: [
            rgb(28, 84, 88),
            rgb(38, 110, 114),
            rgb(50, 140, 144),
            rgb(68, 172, 174),
            rgb(20, 64, 66),
        ],
        clothes: [
            rgb(34, 102, 106),
            rgb(46, 130, 134),
            rgb(60, 160, 164),
            rgb(82, 192, 192),
            rgb(26, 78, 82),
        ],
        dark: rgb(16, 32, 34),
        accent: rgb(160, 255, 230),
    },
    // slate grey
    Palette {
        skin: [rgb(240, 198, 158), rgb(226, 164, 118), rgb(192, 124, 82)],
        hair: [
            rgb(70, 72, 80),
            rgb(94, 96, 106),
            rgb(120, 122, 132),
            rgb(148, 150, 160),
            rgb(52, 54, 62),
        ],
        clothes: [
            rgb(80, 84, 96),
            rgb(104, 108, 122),
            rgb(130, 134, 148),
            rgb(158, 162, 176),
            rgb(60, 64, 74),
        ],
        dark: rgb(24, 24, 30),
        accent: rgb(200, 220, 255),
    },
    // rose
    Palette {
        skin: [rgb(246, 205, 168), rgb(232, 172, 128), rgb(198, 132, 90)],
        hair: [
            rgb(140, 52, 76),
            rgb(174, 68, 96),
            rgb(204, 90, 120),
            rgb(230, 120, 146),
            rgb(110, 40, 58),
        ],
        clothes: [
            rgb(156, 62, 88),
            rgb(188, 80, 110),
            rgb(216, 104, 134),
            rgb(238, 136, 162),
            rgb(122, 48, 68),
        ],
        dark: rgb(38, 20, 28),
        accent: rgb(255, 210, 120),
    },
];

/// The palette for an agent id (stable hash, no randomness).
pub fn palette_for(agent_id: &str) -> Palette {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in agent_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    PALETTES[(hash % 8) as usize]
}

/// Frames in the animation loop for a native phase.
pub fn frames_for(phase: Phase) -> usize {
    match phase {
        Phase::Running => 10,
        _ => 8,
    }
}

// 5x7 bubble glyphs, one byte per row, low 5 bits.
fn glyph(ch: char) -> [u8; 7] {
    match ch {
        '?' => [
            0b01110, 0b10001, 0b00001, 0b00010, 0b00100, 0b00000, 0b00100,
        ],
        '!' => [
            0b00100, 0b00100, 0b00100, 0b00100, 0b00100, 0b00000, 0b00100,
        ],
        'z' => [
            0b00000, 0b00000, 0b11111, 0b00010, 0b00100, 0b01000, 0b11111,
        ],
        '*' => [
            0b00100, 0b10101, 0b01110, 0b11111, 0b01110, 0b10101, 0b00100,
        ],
        _ => [0; 7],
    }
}

fn draw_glyph(img: &mut Image, x: usize, y: usize, ch: char, color: [u8; 4]) {
    let rows = glyph(ch);
    for (dy, row) in rows.iter().enumerate() {
        for dx in 0..5 {
            if row & (0b10000 >> dx) != 0 {
                img.set(x + dx, y + dy, color);
            }
        }
    }
}

fn bubble(img: &mut Image, x: usize, y: usize, ch: char, pal: &Palette) {
    // 11x11 bubble: white field, dark rim, glyph centred.
    img.rect(x, y, 11, 11, pal.dark);
    img.rect(x + 1, y + 1, 9, 9, rgb(250, 248, 240));
    draw_glyph(img, x + 3, y + 2, ch, pal.dark);
}

/// Draw one frame of one agent. Deterministic in (agent_id, phase, frame).
pub fn frame(agent_id: &str, phase: Phase, frame_idx: usize) -> Image {
    let pal = palette_for(agent_id);
    let frames = frames_for(phase);
    let f = frame_idx % frames;
    let mut img = Image::new(CELL_W, CELL_H);
    let dim = matches!(phase, Phase::Queued);
    let shade = |c: [u8; 4]| {
        if dim {
            [
                ((u16::from(c[0]) * 3) / 4) as u8,
                ((u16::from(c[1]) * 3) / 4) as u8,
                ((u16::from(c[2]) * 3) / 4) as u8,
                c[3],
            ]
        } else {
            c
        }
    };

    // Per-state posture parameters.
    let slump = matches!(phase, Phase::Failed);
    let bounce = matches!(phase, Phase::Done) && matches!(f, 2 | 3 | 6 | 7);
    let shake = matches!(phase, Phase::Blocked) && matches!(f, 3 | 4);
    let bob = matches!(phase, Phase::Running) && f % 2 == 1;
    let ox = if shake { 1isize } else { 0 };
    let oy = (if slump { 3isize } else { 0 })
        + (if bounce { -1 } else { 0 })
        + (if bob { 1 } else { 0 });
    let px = |x: isize| -> usize { (24 + ox + x - 24).max(0) as usize };
    let _ = px;
    let x0 = (24 + ox) as usize; // body centre column anchor (centre = 24)
    let y0 = oy.max(0) as usize;
    let _ = x0;

    // Shadow.
    img.rect(12, 60, 24, 3, rgb(24, 20, 28));
    // Legs (pants = darkest clothes tone) + shoes.
    img.rect(18, 48 + y0.min(1), 5, 10, shade(pal.clothes[4]));
    img.rect(25, 48 + y0.min(1), 5, 10, shade(pal.clothes[4]));
    img.rect(17, 58, 6, 3, pal.dark);
    img.rect(25, 58, 6, 3, pal.dark);
    // Torso.
    img.rect(14, 32 + y0, 20, 17, shade(pal.clothes[2]));
    img.rect(14, 32 + y0, 20, 3, shade(pal.clothes[3]));
    img.rect(14, 46 + y0, 20, 2, shade(pal.clothes[0]));
    // Head.
    img.rect(15, 10 + y0, 18, 20, shade(pal.skin[0]));
    img.rect(15, 26 + y0, 18, 4, shade(pal.skin[1]));
    // Hair: cap + sides, two tones.
    img.rect(14, 8 + y0, 20, 6, shade(pal.hair[1]));
    img.rect(14, 8 + y0, 20, 2, shade(pal.hair[3]));
    img.rect(14, 12 + y0, 3, 10, shade(pal.hair[0]));
    img.rect(31, 12 + y0, 3, 10, shade(pal.hair[0]));
    // Face.
    if matches!(phase, Phase::Queued | Phase::Failed) {
        // Closed eyes (lines).
        img.rect(19, 21 + y0, 4, 1, pal.dark);
        img.rect(26, 21 + y0, 4, 1, pal.dark);
    } else {
        img.rect(20, 20 + y0, 2, 3, pal.dark);
        img.rect(27, 20 + y0, 2, 3, pal.dark);
    }
    if slump {
        img.rect(22, 27 + y0, 5, 1, pal.dark); // flat mouth
        // Sweat drop.
        img.set(36, 14 + (f % 3), rgb(140, 200, 255));
        img.set(36, 15 + (f % 3), rgb(140, 200, 255));
    } else {
        img.rect(22, 26 + y0, 5, 1, shade(pal.skin[2])); // mouth shadow line
    }

    // Arms + state business.
    match phase {
        Phase::Running => {
            // Typing arms: alternate reach by frame parity.
            let (la, ra) = if f.is_multiple_of(2) {
                (40, 44)
            } else {
                (44, 40)
            };
            img.rect(9, 34 + y0, 5, la - 34, shade(pal.clothes[1]));
            img.rect(34, 34 + y0, 5, ra - 34, shade(pal.clothes[1]));
            img.rect(9, la, 5, 3, shade(pal.skin[1]));
            img.rect(34, ra, 5, 3, shade(pal.skin[1]));
            if f.is_multiple_of(3) {
                // Motion tick beside the head.
                img.rect(38, 12 + y0, 4, 1, pal.accent);
            }
        }
        Phase::Waiting => {
            // One arm raised (asking), sway by frame.
            let sway = if f % 4 >= 2 { 1 } else { 0 };
            img.rect(34 + sway, 16 + y0, 5, 18, shade(pal.clothes[1]));
            img.rect(34 + sway, 13 + y0, 5, 4, shade(pal.skin[1]));
            img.rect(9, 34 + y0, 5, 12, shade(pal.clothes[1]));
            bubble(&mut img, 36, 0, '?', &pal);
        }
        Phase::Blocked => {
            // Arms crossed.
            img.rect(15, 38 + y0, 18, 3, shade(pal.clothes[0]));
            img.rect(15, 42 + y0, 18, 3, shade(pal.clothes[1]));
            bubble(&mut img, 36, 0, '!', &pal);
        }
        Phase::Queued => {
            img.rect(9, 34 + y0, 5, 12, shade(pal.clothes[1]));
            img.rect(34, 34 + y0, 5, 12, shade(pal.clothes[1]));
            let zy = f % 4;
            draw_glyph(&mut img, 38, 6usize.saturating_sub(zy), 'z', pal.hair[2]);
        }
        Phase::Done => {
            if f >= 4 {
                img.rect(9, 18 + y0, 5, 16, shade(pal.clothes[1]));
                img.rect(34, 18 + y0, 5, 16, shade(pal.clothes[1]));
                img.rect(9, 15 + y0, 5, 4, shade(pal.skin[1]));
                img.rect(34, 15 + y0, 5, 4, shade(pal.skin[1]));
            } else {
                img.rect(9, 34 + y0, 5, 12, shade(pal.clothes[1]));
                img.rect(34, 34 + y0, 5, 12, shade(pal.clothes[1]));
            }
            // Star badge on the chest.
            draw_glyph(&mut img, 21, 36 + y0, '*', pal.accent);
        }
        Phase::Failed => {
            img.rect(9, 36 + y0, 5, 10, shade(pal.clothes[0]));
            img.rect(34, 36 + y0, 5, 10, shade(pal.clothes[0]));
        }
    }
    img
}

/// The filmstrip for one agent: all frames of its phase loop, in a row.
pub fn strip(agent_id: &str, phase: Phase) -> Image {
    let frames = frames_for(phase);
    let mut img = Image::new(CELL_W * frames, CELL_H);
    for f in 0..frames {
        img.blit(&frame(agent_id, phase, f), f * CELL_W, 0);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loops_are_in_the_spec_band() {
        for phase in [
            Phase::Queued,
            Phase::Running,
            Phase::Waiting,
            Phase::Blocked,
            Phase::Done,
            Phase::Failed,
        ] {
            let n = frames_for(phase);
            assert!((8..=12).contains(&n), "{phase:?} loop {n} outside 8..=12");
        }
    }

    #[test]
    fn generation_is_deterministic() {
        let a = strip("lane-alpha", Phase::Running);
        let b = strip("lane-alpha", Phase::Running);
        assert_eq!(a, b);
        let c = strip("lane-beta", Phase::Running);
        assert_ne!(a, c, "different agents must not share one sprite");
    }

    #[test]
    fn frames_actually_animate() {
        let first = frame("lane-alpha", Phase::Running, 0);
        let mut any_diff = false;
        for f in 1..frames_for(Phase::Running) {
            if frame("lane-alpha", Phase::Running, f) != first {
                any_diff = true;
            }
        }
        assert!(any_diff, "a loop of identical frames is not an animation");
    }
}
