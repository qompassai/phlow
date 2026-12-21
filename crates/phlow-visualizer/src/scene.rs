//! The room compositor: agents on a floor grid, one scene frame from
//! (fixture, tick). The same composited frames feed every surface —
//! the PNG captures, the ffmpeg clip, and (downscaled) the terminal
//! rendering — so the surfaces can be compared pixel-for-pixel in
//! origin, which is what a fair trial needs.

use crate::model::AgentView;
use crate::sprites::{CELL_H, CELL_W, Image, frame};
use phlow_lanestatus::Phase;

/// Scene cell: sprite + label plate.
pub const SCENE_CELL_W: usize = 72;
/// Scene cell height.
pub const SCENE_CELL_H: usize = 96;

const WALL: [u8; 4] = [52, 44, 62, 255];
const FLOOR_A: [u8; 4] = [88, 74, 66, 255];
const FLOOR_B: [u8; 4] = [80, 67, 60, 255];
const DESK: [u8; 4] = [122, 84, 52, 255];
const DESK_DARK: [u8; 4] = [96, 64, 40, 255];
const PLATE: [u8; 4] = [28, 24, 34, 255];
const INK: [u8; 4] = [232, 226, 214, 255];

/// Grid columns for a population (deterministic).
pub fn cols_for(n: usize) -> usize {
    if n <= 4 {
        n.max(1)
    } else if n <= 9 {
        3
    } else {
        5
    }
}

/// 3x5 microfont for label plates: rows of 3 bits, glyphs a-z 0-9 -.
fn micro(ch: char) -> [u8; 5] {
    match ch {
        'a' => [2, 5, 7, 5, 5],
        'b' => [6, 5, 6, 5, 6],
        'c' => [3, 4, 4, 4, 3],
        'd' => [6, 5, 5, 5, 6],
        'e' => [7, 4, 6, 4, 7],
        'f' => [7, 4, 6, 4, 4],
        'g' => [3, 4, 5, 5, 3],
        'h' => [5, 5, 7, 5, 5],
        'i' => [7, 2, 2, 2, 7],
        'j' => [1, 1, 1, 5, 2],
        'k' => [5, 5, 6, 5, 5],
        'l' => [4, 4, 4, 4, 7],
        'm' => [5, 7, 7, 5, 5],
        'n' => [5, 7, 7, 7, 5],
        'o' => [2, 5, 5, 5, 2],
        'p' => [6, 5, 6, 4, 4],
        'q' => [2, 5, 5, 6, 3],
        'r' => [6, 5, 6, 5, 5],
        's' => [3, 4, 2, 1, 6],
        't' => [7, 2, 2, 2, 2],
        'u' => [5, 5, 5, 5, 7],
        'v' => [5, 5, 5, 5, 2],
        'w' => [5, 5, 7, 7, 5],
        'x' => [5, 5, 2, 5, 5],
        'y' => [5, 5, 2, 2, 2],
        'z' => [7, 1, 2, 4, 7],
        '0' => [7, 5, 5, 5, 7],
        '1' => [2, 2, 2, 2, 2],
        '2' => [6, 1, 2, 4, 7],
        '3' => [6, 1, 2, 1, 6],
        '4' => [5, 5, 7, 1, 1],
        '5' => [7, 4, 6, 1, 6],
        '6' => [3, 4, 6, 5, 2],
        '7' => [7, 1, 1, 2, 2],
        '8' => [2, 5, 2, 5, 2],
        '9' => [2, 5, 3, 1, 6],
        '-' => [0, 0, 7, 0, 0],
        _ => [0, 0, 0, 0, 0],
    }
}

fn draw_label(img: &mut Image, x: usize, y: usize, text: &str) {
    let mut cx = x;
    for ch in text.chars().take(16) {
        let rows = micro(ch.to_ascii_lowercase());
        for (dy, row) in rows.iter().enumerate() {
            for dx in 0..3 {
                if row & (4 >> dx) != 0 {
                    img.set(cx + dx, y + dy, INK);
                }
            }
        }
        cx += 4;
    }
}

/// Compose one scene frame. `tick` advances every agent's own loop.
pub fn compose(agents: &[AgentView], tick: usize) -> Image {
    let n = agents.len().max(1);
    let cols = cols_for(n);
    let rows = (agents.len() + cols - 1) / cols.max(1);
    let w = cols * SCENE_CELL_W + 16;
    let h = rows.max(1) * SCENE_CELL_H + 16;
    let mut img = Image::new(w, h);
    img.rect(0, 0, w, h, WALL);
    for (i, agent) in agents.iter().enumerate() {
        let cx = 8 + (i % cols) * SCENE_CELL_W;
        let cy = 8 + (i / cols) * SCENE_CELL_H;
        // Floor checker.
        for ty in 0..SCENE_CELL_H / 16 {
            for tx in 0..SCENE_CELL_W / 16 {
                let c = if (tx + ty) % 2 == 0 { FLOOR_A } else { FLOOR_B };
                img.rect(cx + tx * 16, cy + ty * 16, 16, 16, c);
            }
        }
        let phase = Phase::parse(&agent.native_phase).unwrap_or(Phase::Queued);
        let sprite = frame(&agent.agent_id, phase, tick);
        let sx = cx + (SCENE_CELL_W - CELL_W) / 2;
        let sy = cy + 6;
        img.blit(&sprite, sx, sy);
        // Desk in front of working agents.
        if agent.native_phase == "running" {
            img.rect(cx + 10, sy + CELL_H - 4, SCENE_CELL_W - 20, 10, DESK);
            img.rect(cx + 10, sy + CELL_H - 4, SCENE_CELL_W - 20, 3, DESK_DARK);
        }
        // Label plate: first token of the id + native phase initial row.
        img.rect(cx + 4, cy + SCENE_CELL_H - 14, SCENE_CELL_W - 8, 9, PLATE);
        draw_label(&mut img, cx + 6, cy + SCENE_CELL_H - 12, &agent.agent_id);
    }
    img
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VizState;

    fn agent(id: &str, phase: &str) -> AgentView {
        AgentView {
            agent_id: id.to_owned(),
            task_label: "t".to_owned(),
            native_phase: phase.to_owned(),
            state: VizState::Working,
            activity: "s".to_owned(),
            broker_state: None,
            items: None,
            outcome_kind: None,
            heartbeat_age_ms: None,
        }
    }

    #[test]
    fn scene_is_deterministic_and_animates() {
        let agents = vec![agent("lane-a", "running"), agent("lane-b", "blocked")];
        assert_eq!(compose(&agents, 0), compose(&agents, 0));
        assert_ne!(compose(&agents, 0), compose(&agents, 1));
    }
}
