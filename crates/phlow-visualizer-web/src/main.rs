//! The Option-2 trial web stage: a Leptos/WASM Canvas 2D stage.
//!
//! Data flow (the stack determination of record): the native
//! phlow-visualizer binary emits `fixture.json` (the frozen board),
//! `atlas.png` + `atlas.json` (filmstrips, one row per agent), and
//! the HTMX fragments (`roster.html`, `inspector.html`). This app
//! fetches the fixture + atlas, animates the stage on Canvas 2D with
//! drawImage, renders the roster beside it, and lets HTMX own the
//! surround panels (server-emitted fragments, swapped on a poll) —
//! Canvas for the stage, HTMX for the documents around it, exactly
//! as determined.

use leptos::prelude::*;
use leptos::task::spawn_local;
use serde::Deserialize;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;
use web_sys::{HtmlCanvasElement, HtmlImageElement};

#[derive(Deserialize, Clone, Debug)]
struct AtlasRow {
    agent_id: String,
    native_phase: String,
    state: String,
    frames: usize,
    cell_w: usize,
    cell_h: usize,
}

#[derive(Deserialize, Clone, Debug)]
struct Atlas {
    rows: Vec<AtlasRow>,
}

async fn fetch_text(url: &str) -> Result<String, String> {
    let window = web_sys::window().ok_or("no window")?;
    let init = web_sys::RequestInit::new();
    init.set_method("GET");
    let request = web_sys::Request::new_with_str_and_init(url, &init)
        .map_err(|_| "request build failed".to_string())?;
    let resp = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(|_| "fetch failed".to_string())?;
    let resp: web_sys::Response = resp.dyn_into().map_err(|_| "not a response".to_string())?;
    let text = JsFuture::from(resp.text().map_err(|_| "no body".to_string())?)
        .await
        .map_err(|_| "body read failed".to_string())?;
    text.as_string().ok_or_else(|| "body not text".to_string())
}

fn cols_for(n: usize) -> usize {
    if n <= 4 {
        n.max(1)
    } else if n <= 9 {
        3
    } else {
        5
    }
}

#[component]
fn App() -> impl IntoView {
    let (rows, set_rows) = signal(Vec::<AtlasRow>::new());
    let (agents, set_agents) = signal(Vec::<(String, String, String)>::new());
    let canvas_ref = NodeRef::<leptos::html::Canvas>::new();

    spawn_local(async move {
        // Roster data from the fixture.
        if let Ok(text) = fetch_text("/fixture.json").await {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(lanes) = value.get("lanes").and_then(|l| l.as_array()) {
                    let list: Vec<(String, String, String)> = lanes
                        .iter()
                        .map(|lane| {
                            (
                                lane.get("lane_id").and_then(|v| v.as_str()).unwrap_or("?").to_owned(),
                                lane.get("phase").and_then(|v| v.as_str()).unwrap_or("?").to_owned(),
                                lane.get("step").and_then(|v| v.as_str()).unwrap_or("").to_owned(),
                            )
                        })
                        .collect();
                    set_agents.set(list);
                }
            }
        }
        // Atlas manifest, then the atlas image, then animate.
        let atlas: Option<Atlas> = match fetch_text("/atlas.json").await {
            Ok(text) => serde_json::from_str(&text).ok(),
            Err(_) => None,
        };
        let Some(atlas) = atlas else { return };
        set_rows.set(atlas.rows.clone());
        let canvas: Option<HtmlCanvasElement> = canvas_ref.get();
        let Some(canvas) = canvas else { return };
        let n = atlas.rows.len();
        let cols = cols_for(n);
        let grid_rows = (n + cols - 1) / cols.max(1);
        let scale = 2u32;
        canvas.set_width(((cols * 72 + 16) * scale as usize) as u32);
        canvas.set_height(((grid_rows * 96 + 16) * scale as usize) as u32);
        let ctx = canvas
            .get_context("2d")
            .ok()
            .flatten()
            .and_then(|c| c.dyn_into::<web_sys::CanvasRenderingContext2d>().ok());
        let Some(ctx) = ctx else { return };
        ctx.set_image_smoothing_enabled(false);
        let img = HtmlImageElement::new().unwrap();
        img.set_src("/atlas.png");
        let img_ready = img.clone();
        let onload = Closure::once_into_js(move || {
            let img = img_ready.clone();
            let ctx = ctx.clone();
            let rows = atlas.rows.clone();
            let start = web_sys::window()
                .and_then(|w| w.performance())
                .map(|p| p.now())
                .unwrap_or(0.0);
            let f: std::rc::Rc<std::cell::RefCell<Option<Closure<dyn FnMut()>>>> =
                std::rc::Rc::new(std::cell::RefCell::new(None));
            let g = f.clone();
            *g.borrow_mut() = Some(Closure::new(move || {
                let now = web_sys::window()
                    .and_then(|w| w.performance())
                    .map(|p| p.now())
                    .unwrap_or(0.0);
                let tick = ((now - start) / 130.0) as usize;
                let n = rows.len();
                let cols = cols_for(n);
                ctx.set_fill_style_str("#584a42");
                let cw = ((cols * 72 + 16) * 2) as f64;
                let ch = ((((n + cols - 1) / cols) * 96 + 16) * 2) as f64;
                ctx.fill_rect(0.0, 0.0, cw, ch);
                for (i, row) in rows.iter().enumerate() {
                    let frame_idx = tick % row.frames.max(1);
                    let sx = (frame_idx * row.cell_w) as f64;
                    let sy = (i * row.cell_h) as f64;
                    let dx = ((8 + (i % cols) * 72 + 12) * 2) as f64;
                    let dy = ((8 + (i / cols) * 96 + 6) * 2) as f64;
                    let _ = ctx.draw_image_with_html_image_element_and_sw_and_sh_and_dx_and_dy_and_dw_and_dh(
                        &img,
                        sx,
                        sy,
                        row.cell_w as f64,
                        row.cell_h as f64,
                        dx,
                        dy,
                        (row.cell_w * 2) as f64,
                        (row.cell_h * 2) as f64,
                    );
                }
                web_sys::window()
                    .expect("window")
                    .request_animation_frame(
                        f.borrow()
                            .as_ref()
                            .expect("frame callback")
                            .as_ref()
                            .unchecked_ref(),
                    )
                    .expect("raf");
            }));
            web_sys::window()
                .expect("window")
                .request_animation_frame(
                    g.borrow().as_ref().expect("frame callback").as_ref().unchecked_ref(),
                )
                .expect("raf");
        });
        img.set_onload(Some(onload.unchecked_ref()));
    });

    view! {
        <main>
            <section>
                <canvas node_ref=canvas_ref width="400" height="300"></canvas>
                <p class="meta">"Canvas 2D stage — Leptos/WASM. Sprites: phlow-visualizer atlas (estate-authored, deterministic)."</p>
            </section>
            <aside>
                <h2>"Roster (Leptos, from fixture.json)"</h2>
                <ul class="roster">
                    {move || {
                        agents
                            .get()
                            .into_iter()
                            .map(|(id, phase, step)| {
                                view! { <li><strong>{id}</strong> " " <em>{phase}</em> " — " {step}</li> }
                            })
                            .collect_view()
                    }}
                </ul>
                <h2>"HTMX roster panel"</h2>
                <div hx-get="/roster.html" hx-trigger="load, every 5s" hx-swap="innerHTML">
                    "loading roster fragment…"
                </div>
                <h2>"HTMX inspector panel"</h2>
                <div hx-get="/inspector.html" hx-trigger="load, every 5s" hx-swap="innerHTML">
                    "loading inspector fragment…"
                </div>
                <p class="meta">
                    {move || format!("{} agents on stage", rows.get().len())}
                </p>
            </aside>
        </main>
    }
}

fn main() {
    console_error_panic_hook();
    leptos::mount::mount_to_body(App);
}

fn console_error_panic_hook() {
    // Minimal panic hook for the trial (the full
    // console_error_panic_hook crate is not pulled in on purpose).
    std::panic::set_hook(Box::new(|_| {}));
}
