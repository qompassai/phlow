//! Terminal rendering: the scene as truecolor half-blocks.
//!
//! Each terminal cell carries two vertical pixels (upper = foreground,
//! lower = background of U+2580). The scene is downscaled by 2 with
//! nearest sampling first, so a 376x304 scene lands at 188 columns x
//! 76 lines — large, but a capture artefact, and the same renderer
//! drives a live pty unchanged. Below the scene, a text roster gives
//! every agent's state and activity in words: the terminal surface
//! is the one surface where text is free, and the trial uses it.

use crate::model::AgentView;
use crate::sprites::Image;

/// Downscale by an integer factor, nearest neighbour.
pub fn downscale(img: &Image, factor: usize) -> Image {
    let w = img.w / factor;
    let h = img.h / factor;
    let mut out = Image::new(w, h);
    for y in 0..h {
        for x in 0..w {
            out.set(x, y, img.get(x * factor, y * factor));
        }
    }
    out
}

/// Render an image as ANSI half-block text (no trailing reset spam:
/// one reset at the end of each line).
pub fn half_blocks(img: &Image) -> String {
    let mut out = String::new();
    let mut y = 0;
    while y + 1 < img.h {
        let mut last: Option<([u8; 4], [u8; 4])> = None;
        for x in 0..img.w {
            let top = img.get(x, y);
            let bot = img.get(x, y + 1);
            if last != Some((top, bot)) {
                out.push_str(&format!(
                    "\x1b[38;2;{};{};{}m\x1b[48;2;{};{};{}m",
                    top[0], top[1], top[2], bot[0], bot[1], bot[2]
                ));
                last = Some((top, bot));
            }
            out.push('▀');
        }
        out.push_str("\x1b[0m\n");
        y += 2;
    }
    out
}

/// The roster: one line per agent, state in the spec vocabulary,
/// activity in the lane's own words.
pub fn roster(agents: &[AgentView]) -> String {
    let mut out = String::new();
    for a in agents {
        let broker = a.broker_state.as_deref().unwrap_or("-");
        let items = match a.items {
            Some((done, Some(total))) => format!("{done}/{total}"),
            Some((done, None)) => format!("{done}"),
            None => "-".to_owned(),
        };
        out.push_str(&format!(
            "{:<28} {:<16} [{:<7}] broker:{:<9} items:{:<9} {}\n",
            a.agent_id,
            a.state.as_str(),
            a.native_phase,
            broker,
            items,
            a.activity
        ));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_blocks_cover_the_image() {
        let img = Image::new(4, 4);
        let text = half_blocks(&img);
        assert_eq!(text.lines().count(), 2);
        assert!(text.contains('▀'));
    }
}
