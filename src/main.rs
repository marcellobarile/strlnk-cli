mod capture;
mod cli;
mod demo;
mod dish;
mod estimate;
mod geo;
mod kitty;
mod obsmap;
mod orbit;
mod osm;
mod passes;
mod state;
mod ui;

use std::io;
use std::path::Path;
use std::process::ExitCode;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossterm::event::{self, Event, KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use ratatui::DefaultTerminal;

use dish::{DishEvent, DishSource, FakeDish, GrpcDish, LinkState, Router};
use geo::LatLon;
use orbit::fetch::{self, ReqwestHttp};
use orbit::{omm, Orbits};
use osm::Way;
use passes::PassWorker;
use state::AppState;
use ui::map_gfx::{MapGfx, MapImage};
use ui::UiState;

const FRAME: Duration = Duration::from_millis(33);
/// How often the orbit loader asks for fresh data; `load_or_refresh`
/// itself allows at most one CelesTrak request per 2 h.
const ORBIT_RELOAD: Duration = Duration::from_secs(600);
/// `--png` renders the map rect of a 180×50 terminal at 8×16 px cells.
const PNG_COLS: u16 = 113;
const PNG_ROWS: u16 = 46;
const PNG_CELL: (f64, f64) = (8.0, 16.0);
const DEMO_SEED: u64 = 7;

fn main() -> ExitCode {
    let args = match cli::parse_from(std::env::args_os()) {
        Ok(args) => args,
        Err(e) => e.exit(),
    };
    let result = if let Some(cli::Command::CaptureFixtures { dir }) = &args.command {
        capture::run(&args.dish, dir).map_err(|e| e.to_string())
    } else if let Some(dir) = &args.png {
        write_png(dir, site(&args))
    } else {
        run(&args)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("strlnk: {e}");
            ExitCode::FAILURE
        }
    }
}

fn site(args: &cli::Args) -> LatLon {
    LatLon {
        lat: args.lat,
        lon: args.lon,
    }
}

fn unix_now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Renders the demo state once into `<dir>/map.png`.
fn write_png(dir: &Path, site: LatLon) -> Result<(), String> {
    let s = demo::state(site, demo::EPOCH);
    let mut gfx = MapGfx::new();
    let pm = gfx.render(&s, PNG_COLS, PNG_ROWS, PNG_CELL);
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("map.png");
    pm.save_png(&path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{} {}x{}", path.display(), pm.width(), pm.height());
    Ok(())
}

/// Data the live-mode loader threads hand to the UI thread.
enum Loaded {
    Ways(Result<Vec<Way>, String>),
    Orbits(Orbits, Option<f64>),
    OrbitAge(Option<f64>),
    Note(String),
}

/// What the main loop reads from: dish events, live-mode loads, and the
/// offset of the app clock from the system clock (non-zero in demo mode).
struct Inputs {
    dish: Receiver<DishEvent>,
    loaded: Option<Receiver<Loaded>>,
    clock_offset: f64,
}

/// Starts the dish thread and the data loaders, then runs the TUI until
/// the user quits or the dish reflection fails.
fn run(args: &cli::Args) -> Result<(), String> {
    let site = site(args);
    let cell = kitty::cell_px();
    let _ = ui::map_braille::CELL_ASPECT.set(cell.0 / cell.1);
    let gfx = !args.braille && kitty::supported();

    let (dish_tx, dish_rx) = mpsc::channel();
    let source: Box<dyn DishSource> = if args.demo {
        Box::new(FakeDish { seed: DEMO_SEED })
    } else {
        Box::new(GrpcDish {
            endpoint: args.dish.clone(),
        })
    };
    if !args.demo {
        let router = Box::new(Router {
            endpoint: args.router.clone(),
            store: fetch::cache_dir().map(|d| d.join(dish::router::STORE_FILE)),
        });
        let router_tx = dish_tx.clone();
        std::thread::spawn(move || router.run(router_tx));
    }
    std::thread::spawn(move || source.run(dish_tx));

    let (s, inputs) = if args.demo {
        let s = AppState::new(site, demo::ways(site), Some(demo::orbits(site)), None);
        let inputs = Inputs {
            dish: dish_rx,
            loaded: None,
            clock_offset: unix_now() - demo::EPOCH,
        };
        (s, inputs)
    } else {
        let inputs = Inputs {
            dish: dish_rx,
            loaded: Some(spawn_loaders(site)),
            clock_offset: 0.0,
        };
        (AppState::new(site, Vec::new(), None, None), inputs)
    };

    let mut term = ratatui::init();
    kitty::install_panic_hook();
    let mut image = gfx.then(|| MapImage::new(cell));
    let result = event_loop(&mut term, s, &inputs, image.as_mut(), gfx);
    let cleared = match &mut image {
        Some(img) => img.clear(&mut io::stdout()),
        None => Ok(()),
    };
    ratatui::restore();
    result.and(cleared.map_err(|e| e.to_string()))
}

/// Live mode: OSM ways once, and orbits now and every 10 min, each on its
/// own thread so the UI starts at once.
fn spawn_loaders(site: LatLon) -> Receiver<Loaded> {
    let (tx, rx) = mpsc::channel();
    let Some(dir) = fetch::cache_dir() else {
        let _ = tx.send(Loaded::Note("NO CACHE DIR".into()));
        return rx;
    };
    let osm_tx = tx.clone();
    let osm_dir = dir.clone();
    std::thread::spawn(move || {
        let ways = ReqwestHttp::new().and_then(|http| osm::load(&osm_dir, site, &http));
        let _ = osm_tx.send(Loaded::Ways(ways));
    });
    std::thread::spawn(move || load_orbits(&dir, site, &tx));
    rx
}

/// Loads orbits every 10 min, sending new orbits when the cached OMM text
/// changed and only its age otherwise. Returns when the UI is gone.
fn load_orbits(dir: &Path, site: LatLon, tx: &Sender<Loaded>) {
    let http = match ReqwestHttp::new() {
        Ok(http) => http,
        Err(e) => {
            let _ = tx.send(Loaded::Note(format!("TLE HTTP {e}")));
            return;
        }
    };
    let mut last: Option<String> = None;
    loop {
        let (json, age) = fetch::load_or_refresh(dir, unix_now(), &http);
        let msg = match json {
            Some(json) if last.as_ref() != Some(&json) => {
                let (sats, _) = omm::parse(&json);
                last = Some(json);
                if sats.is_empty() {
                    Loaded::Note("TLE CACHE UNUSABLE".into())
                } else {
                    Loaded::Orbits(Orbits::new(sats, site), age)
                }
            }
            _ => Loaded::OrbitAge(age),
        };
        if tx.send(msg).is_err() {
            return;
        }
        std::thread::sleep(ORBIT_RELOAD);
    }
}

/// Draws at 30 fps and shows the map image through `image` when given.
/// Keys: `q`/`Esc`/Ctrl-C quit, `+`/`-` zoom. A dish reflection failure is an
/// error naming the endpoint.
fn event_loop(
    term: &mut DefaultTerminal,
    mut s: AppState,
    inputs: &Inputs,
    mut image: Option<&mut MapImage>,
    gfx: bool,
) -> Result<(), String> {
    let start = Instant::now();
    let worker = PassWorker::spawn();
    let mut out = io::stdout();
    for frame in 0u64.. {
        let frame_start = Instant::now();
        let now = unix_now() - inputs.clock_offset;
        for ev in inputs.dish.try_iter() {
            s.on_dish(shift_event(ev, inputs.clock_offset)?);
        }
        if let Some(rx) = &inputs.loaded {
            for l in rx.try_iter() {
                apply_loaded(&mut s, l);
            }
        }
        if let Some(set) = worker.latest() {
            s.set_passes(set);
        }
        s.tick(now);
        if let Some((orbits, from)) = s.take_pass_request(now) {
            worker.request(orbits, from);
        }

        let ui = UiState {
            gfx,
            since_start: start.elapsed().as_secs_f64(),
            rng: frame,
        };
        let mut rect = None;
        term.draw(|f| rect = ui::render(f, &s, &ui))
            .map_err(|e| e.to_string())?;
        if let Some(img) = image.as_deref_mut() {
            img.present(&mut out, &s, rect, Instant::now())
                .map_err(|e| e.to_string())?;
        }

        let wait = FRAME.saturating_sub(frame_start.elapsed());
        if !event::poll(wait).map_err(|e| e.to_string())? {
            continue;
        }
        match event::read().map_err(|e| e.to_string())? {
            Event::Key(k) if k.kind == KeyEventKind::Press && is_quit(&k) => return Ok(()),
            Event::Key(k) if k.kind == KeyEventKind::Press => match k.code {
                KeyCode::Char('+') | KeyCode::Char('=') => s.zoom_in(),
                KeyCode::Char('-') => s.zoom_out(),
                _ => {}
            },
            Event::Resize(..) => {
                if let Some(img) = image.as_deref_mut() {
                    img.clear(&mut out).map_err(|e| e.to_string())?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Whether `k` quits: `q`, `Esc` or Ctrl-C.
fn is_quit(k: &KeyEvent) -> bool {
    match k.code {
        KeyCode::Char('q') | KeyCode::Esc => true,
        KeyCode::Char('c') => k.modifiers.contains(KeyModifiers::CONTROL),
        _ => false,
    }
}

/// Moves map timestamps onto the app clock, and turns a fatal reflection
/// failure (`ApiChanged("reflection: <endpoint>: …")`) into an error.
fn shift_event(ev: DishEvent, clock_offset: f64) -> Result<DishEvent, String> {
    match ev {
        DishEvent::Link(LinkState::ApiChanged(m)) if m.starts_with("reflection: ") => {
            Err(format!("dish {m}"))
        }
        DishEvent::Map(m, unix) => Ok(DishEvent::Map(m, unix - clock_offset)),
        ev => Ok(ev),
    }
}

fn apply_loaded(s: &mut AppState, l: Loaded) {
    match l {
        Loaded::Ways(Ok(ways)) => s.ways = ways,
        Loaded::Ways(Err(e)) => s.note(format!("OSM {e}")),
        Loaded::Orbits(orbits, age) => s.set_orbits(orbits, age),
        Loaded::OrbitAge(age) => s.orbit_age_s = age,
        Loaded::Note(msg) => s.note(msg),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ctrl_c_quits_like_q() {
        use crossterm::event::{KeyEvent, KeyModifiers};
        let key = |c, m| KeyEvent::new(c, m);
        assert!(is_quit(&key(KeyCode::Char('c'), KeyModifiers::CONTROL)));
        assert!(is_quit(&key(KeyCode::Char('q'), KeyModifiers::NONE)));
        assert!(is_quit(&key(KeyCode::Esc, KeyModifiers::NONE)));
        assert!(!is_quit(&key(KeyCode::Char('c'), KeyModifiers::NONE)));
        assert!(!is_quit(&key(KeyCode::Char('+'), KeyModifiers::NONE)));
    }

    #[test]
    fn reflection_failure_is_fatal_and_names_endpoint() {
        let ev = DishEvent::Link(LinkState::ApiChanged(
            "reflection: 192.168.100.1:9200: unavailable".into(),
        ));
        let err = shift_event(ev, 0.0).unwrap_err();
        assert!(err.contains("192.168.100.1:9200"), "{err}");
    }

    #[test]
    fn other_api_change_is_shown_not_fatal() {
        let ev = DishEvent::Link(LinkState::ApiChanged("h:1: get_status: field".into()));
        assert!(shift_event(ev.clone(), 0.0).is_ok_and(|e| e == ev));
    }

    #[test]
    fn demo_map_timestamps_follow_demo_clock() {
        let ev = DishEvent::Link(LinkState::Connected);
        assert_eq!(shift_event(ev.clone(), 50.0), Ok(ev));
        let map = dish::ObstructionMap {
            rows: 1,
            cols: 1,
            snr: vec![1.0],
            max_theta_deg: 80.0,
            min_el_deg: 10.0,
            frame: dish::Frame::Earth,
        };
        let shifted = shift_event(DishEvent::Map(map.clone(), 1000.0), 50.0);
        assert_eq!(shifted, Ok(DishEvent::Map(map, 950.0)));
    }
}
