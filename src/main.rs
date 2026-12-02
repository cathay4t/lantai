mod markdown;

use std::{
    cell::RefCell,
    collections::BTreeMap,
    env, fs,
    path::{Path, PathBuf},
    rc::Rc,
};

use arboard::Clipboard;
use serde::{Deserialize, Serialize};
use slint::{Model, ModelRc, VecModel};

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    let Some(path) = env::args_os().nth(1).map(PathBuf::from) else {
        eprintln!("usage: lantai <file.md>");
        std::process::exit(2);
    };
    let path = fs::canonicalize(&path).unwrap_or(path);

    let ui = AppWindow::new()?;
    ui.set_mono_family(monospace_family().into());
    let settings = Settings::load();
    let viewer = Rc::new(RefCell::new(Viewer::new(path, settings)));
    let block_positions = Rc::new(RefCell::new(Vec::<f32>::new()));
    let selection = Rc::new(RefCell::new(SelectionState::default()));
    let clipboard = Rc::new(RefCell::new(None::<Clipboard>));

    {
        let mut viewer = viewer.borrow_mut();
        viewer.apply_to_ui(&ui);
        viewer.update_blocks(&ui);
        ui.set_doc_title(viewer.title().into());
    }

    let weak = ui.as_weak();
    let state = Rc::clone(&viewer);
    ui.on_settings_changed(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let mut viewer = state.borrow_mut();
        viewer.settings = Settings::from_ui(&ui);
        viewer.settings.save();
    });

    let weak = ui.as_weak();
    let state = Rc::clone(&viewer);
    let selection_state = Rc::clone(&selection);
    ui.on_reload_requested(move || {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        state.borrow_mut().reload(&ui);
        selection_state.borrow_mut().clear();
        ui.set_selection_rects(ModelRc::new(VecModel::from(Vec::<
            SelectionRect,
        >::new())));
    });

    let state = Rc::clone(&block_positions);
    let selection_state = Rc::clone(&selection);
    ui.on_block_positioned(move |index, x, y, _width, _height| {
        let index = index.max(0) as usize;
        let mut positions = state.borrow_mut();
        if positions.len() <= index {
            positions.resize(index + 1, 0.0);
        }
        positions[index] = y;
        selection_state
            .borrow_mut()
            .set_block(index, BlockGeometry { x, y });
    });

    let weak = ui.as_weak();
    let state = Rc::clone(&selection);
    ui.on_text_run_laid_out(move |layout| {
        let mut selection = state.borrow_mut();
        selection.set_run(layout);
        if selection.anchor.is_some()
            && let Some(ui) = weak.upgrade()
        {
            ui.set_selection_rects(ModelRc::new(VecModel::from(
                selection.selection_rects(),
            )));
        }
    });

    let weak = ui.as_weak();
    let state = Rc::clone(&selection);
    let selection_clipboard = Rc::clone(&clipboard);
    ui.on_selection_pointer(move |kind, x, y, extend| {
        let (rects, selected) = {
            let mut selection = state.borrow_mut();
            match kind {
                0 => selection.begin(x, y, extend),
                1 => selection.drag(x, y),
                2 => selection.finish(),
                3 => selection.cancel(),
                _ => {}
            }
            let selected = if kind == 2 {
                selection.selected_text()
            } else {
                String::new()
            };
            (selection.selection_rects(), selected)
        };
        if let Some(ui) = weak.upgrade() {
            ui.set_selection_rects(ModelRc::new(VecModel::from(rects)));
        }
        // On Linux the primary selection is what middle-click pastes.
        // Keep it in sync with the mouse selection, like a normal TextInput.
        if kind == 2 {
            set_clipboard_text(&selection_clipboard, &selected, true);
        }
    });

    let state = Rc::clone(&selection);
    let copy_clipboard = Rc::clone(&clipboard);
    ui.on_copy_requested(move || {
        let selected = state.borrow().selected_text();
        set_clipboard_text(&copy_clipboard, &selected, false);
    });

    let weak = ui.as_weak();
    let state = Rc::clone(&viewer);
    let positions = Rc::clone(&block_positions);
    ui.on_search_requested(move |query, forward| {
        let Some(ui) = weak.upgrade() else {
            return;
        };
        let (result, matches, current) = {
            let mut viewer = state.borrow_mut();
            let result = viewer.search(query.as_str(), forward);
            (result, viewer.search_matches.clone(), viewer.search_from)
        };
        update_block_highlights(
            &ui,
            &matches,
            if result.is_some() { current } else { None },
        );
        match result {
            Some(hit) => {
                ui.set_search_status(
                    format!("{}/{}", hit.ordinal, hit.total).into(),
                );
                ui.set_search_match(hit.block as i32);
                ui.set_search_highlight_range(ModelRc::new(VecModel::from(
                    vec![hit.start as i32, hit.end as i32],
                )));
                if let Some(&y) = positions.borrow().get(hit.block) {
                    ui.invoke_scroll_to_position(y);
                }
            }
            None => {
                ui.set_search_status("no matches".into());
                ui.set_search_match(-1);
                ui.set_search_highlight_range(ModelRc::new(VecModel::from(
                    Vec::<i32>::new(),
                )));
            }
        }
    });

    let state = Rc::clone(&viewer);
    ui.on_quit_requested(move || {
        state.borrow().settings.save();
        let _ = slint::quit_event_loop();
    });

    ui.on_open_link(|url| {
        let _ = std::process::Command::new("xdg-open")
            .arg(url.as_str())
            .spawn();
    });

    let state = Rc::clone(&viewer);
    ui.window().on_close_requested(move || {
        state.borrow().settings.save();
        slint::CloseRequestResponse::HideWindow
    });

    ui.run()
}

/// Resolves the platform's preferred monospace family.
///
/// Slint looks up `default-font-family` as a family *name*, so the CSS generic
/// keyword `"monospace"` falls back to the proportional default font. Asking
/// the font collection for the generic family yields a concrete name that
/// Slint can match.
fn monospace_family() -> String {
    let mut collection = slint::fontique_011::shared_collection();
    let families: Vec<_> = collection
        .generic_families(
            slint::fontique_011::fontique::GenericFamily::Monospace,
        )
        .collect();
    families
        .first()
        .and_then(|family| collection.family_name(*family))
        .map(str::to_owned)
        .unwrap_or_else(|| "monospace".to_owned())
}

fn window_title(path: &Path) -> String {
    let name = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    format!("{name} - lantai")
}

fn load(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map_err(|err| format!("{}: {err}", path.display()))
}

/// Default interface font size in points, equivalent to 20 pixels.
const DEFAULT_FONT_SIZE_PT: f32 = 15.0;

#[derive(Clone, Serialize, Deserialize)]
#[serde(default)]
struct Settings {
    accent: [u8; 3],
    /// Interface font size in points.
    font_size: f32,
    /// Vertical spacing between document blocks in pixels.
    line_spacing: f32,
    /// Text color override; `None` uses the default text color.
    text_color: Option<[u8; 3]>,
    /// Background color override; `None` uses black.
    background: Option<[u8; 3]>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            accent: [79, 123, 208],
            font_size: DEFAULT_FONT_SIZE_PT,
            line_spacing: 10.0,
            text_color: None,
            background: None,
        }
    }
}

impl Settings {
    fn load() -> Self {
        let Some(path) = config_path() else {
            return Self::default();
        };
        let Ok(text) = fs::read_to_string(&path) else {
            return Self::default();
        };
        match rmsd_yaml::from_str(&text) {
            Ok(settings) => settings,
            Err(err) => {
                eprintln!("failed to parse {}: {err}", path.display());
                Self::default()
            }
        }
    }

    fn save(&self) {
        let Some(path) = config_path() else {
            return;
        };
        let Ok(text) = rmsd_yaml::to_string(self) else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Err(err) = fs::write(&path, text) {
            eprintln!("failed to write {}: {err}", path.display());
        }
    }

    fn from_ui(ui: &AppWindow) -> Self {
        Self {
            accent: [
                channel(ui.get_accent_r()),
                channel(ui.get_accent_g()),
                channel(ui.get_accent_b()),
            ],
            font_size: ui.get_font_size() * 3.0 / 4.0,
            line_spacing: ui.get_line_spacing(),
            text_color: ui.get_custom_fg().then(|| {
                [
                    channel(ui.get_fg_r()),
                    channel(ui.get_fg_g()),
                    channel(ui.get_fg_b()),
                ]
            }),
            background: ui.get_custom_bg().then(|| {
                [
                    channel(ui.get_bg_r()),
                    channel(ui.get_bg_g()),
                    channel(ui.get_bg_b()),
                ]
            }),
        }
    }
}

fn channel(value: f32) -> u8 {
    value.clamp(0.0, 255.0).round() as u8
}

fn set_clipboard_text(
    clipboard: &Rc<RefCell<Option<Clipboard>>>,
    text: &str,
    primary: bool,
) {
    if text.is_empty() {
        return;
    }
    let Ok(mut clipboard) = clipboard.try_borrow_mut() else {
        return;
    };
    if clipboard.is_none() {
        *clipboard = Clipboard::new().ok();
    }
    let Some(clipboard) = clipboard.as_mut() else {
        return;
    };

    #[cfg(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "android",
            target_os = "emscripten"
        ))
    ))]
    let result = if primary {
        use arboard::{LinuxClipboardKind, SetExtLinux};
        clipboard
            .set()
            .clipboard(LinuxClipboardKind::Primary)
            .text(text.to_owned())
    } else {
        clipboard.set_text(text.to_owned())
    };

    #[cfg(not(all(
        unix,
        not(any(
            target_os = "macos",
            target_os = "android",
            target_os = "emscripten"
        ))
    )))]
    let result = clipboard.set_text(text.to_owned());

    if let Err(err) = result
        && !primary
    {
        eprintln!("failed to copy selection: {err}");
    }
}

fn config_path() -> Option<PathBuf> {
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| {
            env::var_os("HOME").map(|home| Path::new(&home).join(".config"))
        })?;
    Some(base.join("lantai.yml"))
}

struct Viewer {
    path: PathBuf,
    document: Result<String, String>,
    settings: Settings,
    block_texts: Vec<String>,
    search_query: String,
    search_matches: Vec<SearchMatch>,
    search_from: Option<usize>,
}

#[derive(Clone, Copy)]
struct SearchMatch {
    block: usize,
    start: usize,
    end: usize,
}

impl Viewer {
    fn new(path: PathBuf, settings: Settings) -> Self {
        let document = load(&path);
        Self {
            path,
            document,
            settings,
            block_texts: Vec::new(),
            search_query: String::new(),
            search_matches: Vec::new(),
            search_from: None,
        }
    }

    fn title(&self) -> String {
        window_title(&self.path)
    }

    fn apply_to_ui(&self, ui: &AppWindow) {
        let settings = &self.settings;
        ui.set_font_size(settings.font_size * 4.0 / 3.0);
        ui.set_line_spacing(settings.line_spacing);

        let accent = settings.accent;
        ui.set_accent_r(f32::from(accent[0]));
        ui.set_accent_g(f32::from(accent[1]));
        ui.set_accent_b(f32::from(accent[2]));

        let [fg_r, fg_g, fg_b] =
            settings.text_color.unwrap_or([0x60, 0xff, 0x00]);
        ui.set_custom_fg(settings.text_color.is_some());
        ui.set_fg_r(f32::from(fg_r));
        ui.set_fg_g(f32::from(fg_g));
        ui.set_fg_b(f32::from(fg_b));

        let [bg_r, bg_g, bg_b] = settings.background.unwrap_or([0, 0, 0]);
        ui.set_custom_bg(settings.background.is_some());
        ui.set_bg_r(f32::from(bg_r));
        ui.set_bg_g(f32::from(bg_g));
        ui.set_bg_b(f32::from(bg_b));
    }

    fn update_blocks(&mut self, ui: &AppWindow) {
        let base_dir = self.path.parent().unwrap_or_else(|| Path::new("."));
        let blocks = match &self.document {
            Ok(text) => markdown::blocks_from_markdown(text, base_dir),
            Err(err) => {
                vec![markdown::plain_block(&format!(
                    "failed to read file: {err}"
                ))]
            }
        };
        self.block_texts =
            blocks.iter().map(|block| block.text.to_string()).collect();
        self.search_query.clear();
        self.search_matches.clear();
        self.search_from = None;
        ui.set_search_match(-1);
        ui.set_search_highlight_range(ModelRc::new(VecModel::from(
            Vec::<i32>::new(),
        )));
        ui.set_blocks(ModelRc::new(VecModel::from(blocks)));
    }

    fn reload(&mut self, ui: &AppWindow) {
        self.document = load(&self.path);
        self.update_blocks(ui);
    }

    /// Finds the next occurrence of `query` in the requested direction.
    fn search(&mut self, query: &str, forward: bool) -> Option<SearchHit> {
        if query != self.search_query {
            self.search_query = query.to_owned();
            self.search_matches =
                find_all_case_insensitive(&self.block_texts, query);
            self.search_from = None;
        }
        let total = self.search_matches.len();
        if total == 0 {
            return None;
        }

        let index = match (self.search_from, forward) {
            (None, true) => 0,
            (None, false) => total - 1,
            (Some(index), true) => (index + 1) % total,
            (Some(index), false) => (index + total - 1) % total,
        };
        self.search_from = Some(index);

        let hit = self.search_matches[index];
        Some(SearchHit {
            block: hit.block,
            ordinal: index + 1,
            total,
            start: hit.start,
            end: hit.end,
        })
    }
}

struct SearchHit {
    block: usize,
    ordinal: usize,
    total: usize,
    start: usize,
    end: usize,
}

#[derive(Clone, Copy)]
struct BlockGeometry {
    x: f32,
    y: f32,
}

#[derive(Clone)]
struct RunLayout {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
    font_size: f32,
    text: String,
    offsets: Vec<usize>,
    xs: Vec<f32>,
    ys: Vec<f32>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct DocPos {
    block: usize,
    run: i32,
    offset: usize,
}

#[derive(Default)]
struct SelectionState {
    blocks: BTreeMap<usize, BlockGeometry>,
    runs: BTreeMap<(usize, i32), RunLayout>,
    anchor: Option<DocPos>,
    focus: Option<DocPos>,
    dragging: bool,
}

impl SelectionState {
    fn clear(&mut self) {
        *self = Self::default();
    }

    fn set_block(&mut self, index: usize, geometry: BlockGeometry) {
        self.blocks.insert(index, geometry);
    }

    fn set_run(&mut self, layout: TextRunLayout) {
        let block = layout.block.max(0) as usize;
        let run = layout.run;
        let xs: Vec<f32> = layout.xs.iter().collect();
        let ys: Vec<f32> = layout.ys.iter().collect();
        let offsets: Vec<usize> =
            layout.offsets.iter().map(|o| o.max(0) as usize).collect();
        if xs.len() != offsets.len() || ys.len() != offsets.len() {
            // The timer may have restarted while a previous batch was being
            // collected. Keep the last complete mapping instead of using a
            // partial one.
            return;
        }
        self.runs.insert(
            (block, run),
            RunLayout {
                x: layout.x,
                y: layout.y,
                width: layout.width,
                height: layout.height,
                font_size: layout.font_size,
                text: layout.text.to_string(),
                offsets,
                xs,
                ys,
            },
        );
    }

    fn begin(&mut self, x: f32, y: f32, extend: bool) {
        let hit = self.hit_test(x, y);
        if extend && self.anchor.is_some() {
            self.focus = hit;
        } else {
            self.anchor = hit;
            self.focus = hit;
        }
        self.dragging = true;
    }

    fn drag(&mut self, x: f32, y: f32) {
        if self.dragging {
            self.focus = self.hit_test(x, y);
        }
    }

    fn finish(&mut self) {
        self.dragging = false;
    }

    fn cancel(&mut self) {
        self.dragging = false;
    }

    fn hit_test(&self, x: f32, y: f32) -> Option<DocPos> {
        let mut best: Option<(f32, DocPos)> = None;
        for ((block, run_id), run) in &self.runs {
            if run.text.is_empty() {
                continue;
            }
            let Some(geometry) = self.blocks.get(block) else {
                continue;
            };
            let left = geometry.x + run.x;
            let top = geometry.y + run.y;
            let right = left + run.width.max(1.0);
            let bottom = top + run.height.max(1.0);
            let dx = if x < left {
                left - x
            } else if x > right {
                x - right
            } else {
                0.0
            };
            let dy = if y < top {
                top - y
            } else if y > bottom {
                y - bottom
            } else {
                0.0
            };
            // Prefer the closest line over the closest column. This makes a
            // drag in the empty space to the right of a line select that line
            // rather than a nearby table cell or block.
            let score = dy * 1000.0 + dx;
            if best.is_none_or(|(best_score, _)| score < best_score) {
                let offset = offset_at(run, x - left, y - top);
                best = Some((
                    score,
                    DocPos {
                        block: *block,
                        run: *run_id,
                        offset,
                    },
                ));
            }
        }
        best.map(|(_, position)| position)
    }

    fn ordered_positions(&self) -> Option<(DocPos, DocPos)> {
        let anchor = self.anchor?;
        let focus = self.focus?;
        if anchor == focus {
            return None;
        }
        let order = self.run_order();
        let a = order
            .iter()
            .position(|key| *key == (anchor.block, anchor.run))?;
        let f = order
            .iter()
            .position(|key| *key == (focus.block, focus.run))?;
        if (a, anchor.offset) <= (f, focus.offset) {
            Some((anchor, focus))
        } else {
            Some((focus, anchor))
        }
    }

    fn run_order(&self) -> Vec<(usize, i32)> {
        self.runs.keys().copied().collect()
    }

    fn selected_text(&self) -> String {
        let Some((start, end)) = self.ordered_positions() else {
            return String::new();
        };
        let order = self.run_order();
        let Some(start_rank) = order
            .iter()
            .position(|key| *key == (start.block, start.run))
        else {
            return String::new();
        };
        let Some(end_rank) =
            order.iter().position(|key| *key == (end.block, end.run))
        else {
            return String::new();
        };

        let mut result = String::new();
        for (rank, key) in
            order.iter().enumerate().take(end_rank + 1).skip(start_rank)
        {
            let key = *key;
            let Some(run) = self.runs.get(&key) else {
                continue;
            };
            let from = if rank == start_rank { start.offset } else { 0 };
            let to = if rank == end_rank {
                end.offset
            } else {
                run.text.len()
            };
            let (from, to) = (from.min(run.text.len()), to.min(run.text.len()));
            if from < to {
                result.push_str(&run.text[from..to]);
            }
            if rank < end_rank {
                let next = order[rank + 1];
                if next.0 != key.0 || next.1 / 1000 != key.1 / 1000 {
                    result.push('\n');
                } else {
                    result.push('\t');
                }
            }
        }
        result
    }

    fn selection_rects(&self) -> Vec<SelectionRect> {
        let Some((start, end)) = self.ordered_positions() else {
            return Vec::new();
        };
        let order = self.run_order();
        let Some(start_rank) = order
            .iter()
            .position(|key| *key == (start.block, start.run))
        else {
            return Vec::new();
        };
        let Some(end_rank) =
            order.iter().position(|key| *key == (end.block, end.run))
        else {
            return Vec::new();
        };

        let mut rects = Vec::new();
        for (rank, key) in
            order.iter().enumerate().take(end_rank + 1).skip(start_rank)
        {
            let key = *key;
            let Some(run) = self.runs.get(&key) else {
                continue;
            };
            let Some(geometry) = self.blocks.get(&key.0) else {
                continue;
            };
            let from = if rank == start_rank { start.offset } else { 0 };
            let to = if rank == end_rank {
                end.offset
            } else {
                run.text.len()
            };
            push_run_rects(run, geometry, from, to, &mut rects);
        }
        rects
    }
}

fn same_line(a: f32, b: f32) -> bool {
    (a - b).abs() <= 0.75
}

fn line_height(run: &RunLayout, line_y: f32) -> f32 {
    run.ys
        .iter()
        .copied()
        .filter(|y| *y > line_y + 0.75)
        .reduce(f32::min)
        .map(|next| (next - line_y).max(1.0))
        .unwrap_or_else(|| (run.font_size * 1.35).max(1.0))
}

fn char_end_x(run: &RunLayout, index: usize, line_y: f32) -> f32 {
    let x = run.xs[index];
    if let Some(next_x) = run
        .xs
        .get(index + 1)
        .zip(run.ys.get(index + 1))
        .filter(|(_, next_y)| same_line(**next_y, line_y))
        .map(|(next_x, _)| *next_x)
    {
        return next_x;
    }
    let advance = if index > 0 && same_line(run.ys[index - 1], line_y) {
        (x - run.xs[index - 1]).abs().max(run.font_size * 0.3)
    } else {
        run.font_size * 0.55
    };
    x + advance
}

fn offset_at(run: &RunLayout, x: f32, y: f32) -> usize {
    let count = run.offsets.len();
    if count == 0 || run.text.is_empty() {
        return 0;
    }

    let mut lines: Vec<(f32, Vec<usize>)> = Vec::new();
    for (index, line_y) in run.ys.iter().copied().take(count).enumerate() {
        if let Some((last_y, indices)) = lines.last_mut()
            && same_line(*last_y, line_y)
        {
            indices.push(index);
            continue;
        }
        lines.push((line_y, vec![index]));
    }
    if lines.is_empty() {
        return 0;
    }

    let mut best_line = 0;
    let mut best_distance = f32::INFINITY;
    for (line_index, (line_y, _)) in lines.iter().enumerate() {
        let height = line_height(run, *line_y);
        let distance = if y < *line_y {
            *line_y - y
        } else if y > line_y + height {
            y - (line_y + height)
        } else {
            0.0
        };
        if distance < best_distance {
            best_distance = distance;
            best_line = line_index;
        }
    }

    let mut indices = lines[best_line].1.clone();
    indices.sort_by(|a, b| {
        run.xs[*a]
            .partial_cmp(&run.xs[*b])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.cmp(b))
    });

    let first = indices[0];
    if x <= run.xs[first] {
        return run.offsets[first];
    }

    for pair in indices.windows(2) {
        let a = pair[0];
        let b = pair[1];
        let ax = run.xs[a];
        let bx = run.xs[b];
        if x < ax {
            return run.offsets[a];
        }
        if x <= (ax + bx) / 2.0 {
            return run.offsets[a];
        }
        if x < bx {
            return run.offsets[b];
        }
    }

    let last = *indices.last().expect("line has at least one point");
    let advance = if indices.len() >= 2 {
        let previous = indices[indices.len() - 2];
        (run.xs[last] - run.xs[previous])
            .abs()
            .max(run.font_size * 0.25)
    } else {
        run.font_size * 0.55
    };
    if x <= run.xs[last] + advance / 2.0 {
        run.offsets[last]
    } else if last + 1 < count {
        run.offsets[last + 1]
    } else {
        run.text.len()
    }
}

fn push_run_rects(
    run: &RunLayout,
    geometry: &BlockGeometry,
    from: usize,
    to: usize,
    rects: &mut Vec<SelectionRect>,
) {
    let count = run.offsets.len();
    if from >= to || count == 0 {
        return;
    }
    let mut index = run.offsets.partition_point(|offset| *offset < from);
    while index < count && run.offsets[index] < to {
        let line_y = run.ys[index];
        let mut start_x = run.xs[index];
        let mut end_x = char_end_x(run, index, line_y);
        let mut next = index + 1;
        while next < count
            && run.offsets[next] < to
            && same_line(run.ys[next], line_y)
        {
            end_x = char_end_x(run, next, line_y);
            next += 1;
        }
        let width = (end_x - start_x).abs();
        if width > 0.1 {
            if end_x < start_x {
                std::mem::swap(&mut start_x, &mut end_x);
            }
            rects.push(SelectionRect {
                x: geometry.x + run.x + start_x,
                y: geometry.y + run.y + line_y,
                width,
                height: line_height(run, line_y),
            });
        }
        index = next;
    }
}

/// Stores every non-focused match in its block so the UI can paint them all,
/// with the focused match handled separately by `search-match`.
fn update_block_highlights(
    ui: &AppWindow,
    matches: &[SearchMatch],
    current: Option<usize>,
) {
    let model = ui.get_blocks();
    let count = model.row_count();
    let mut per_block: Vec<Vec<SearchHighlight>> = vec![Vec::new(); count];
    for (index, hit) in matches.iter().enumerate() {
        if current == Some(index) || hit.block >= count {
            continue;
        }
        per_block[hit.block].push(SearchHighlight {
            start: hit.start as i32,
            end: hit.end as i32,
        });
    }

    for (index, ranges) in per_block.into_iter().enumerate() {
        let Some(mut block) = model.row_data(index) else {
            continue;
        };
        let unchanged = block.highlights.row_count() == ranges.len()
            && block.highlights.iter().zip(&ranges).all(|(have, want)| {
                have.start == want.start && have.end == want.end
            });
        if unchanged {
            continue;
        }
        block.highlights = ModelRc::new(VecModel::from(ranges));
        model.set_row_data(index, block);
    }
}

/// Finds every occurrence of `needle` across `blocks`, ignoring case, in
/// document order. Ranges are byte offsets into each block's text.
fn find_all_case_insensitive(
    blocks: &[String],
    needle: &str,
) -> Vec<SearchMatch> {
    let needle = needle.to_lowercase();
    let mut matches = Vec::new();
    if needle.is_empty() {
        return matches;
    }
    for (block, text) in blocks.iter().enumerate() {
        for (start, end) in find_ranges(text, &needle) {
            matches.push(SearchMatch { block, start, end });
        }
    }
    matches
}

/// Returns the byte ranges in `haystack` that match the already-lowercased
/// `needle`, mapping positions in the lowercased text back to the original.
fn find_ranges(haystack: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut lowered = String::with_capacity(haystack.len());
    // Maps each byte offset in `lowered` to the byte offset of the original
    // character that produced it, plus one entry for the end of the text.
    let mut boundaries = Vec::with_capacity(haystack.len() + 1);
    for (offset, ch) in haystack.char_indices() {
        boundaries.push((lowered.len(), offset));
        for lower in ch.to_lowercase() {
            lowered.push(lower);
        }
    }
    boundaries.push((lowered.len(), haystack.len()));

    let map_offset = |lower: usize| {
        boundaries
            .binary_search_by_key(&lower, |&(lo, _)| lo)
            .ok()
            .map(|index| boundaries[index].1)
    };

    let mut ranges = Vec::new();
    let mut search_from = 0;
    while let Some(position) = lowered[search_from..].find(needle) {
        let start = search_from + position;
        let end = start + needle.len();
        if let (Some(start), Some(end)) = (map_offset(start), map_offset(end)) {
            ranges.push((start, end));
        }
        search_from = end.max(start + 1);
    }
    ranges
}

#[cfg(test)]
mod tests {
    use super::{Settings, find_all_case_insensitive};

    #[test]
    fn settings_round_trip() {
        let settings = Settings {
            accent: [12, 34, 56],
            font_size: 13.5,
            line_spacing: 24.0,
            text_color: Some([80, 220, 100]),
            background: Some([10, 20, 30]),
        };
        let text = rmsd_yaml::to_string(&settings).unwrap();
        let parsed: Settings = rmsd_yaml::from_str(&text).unwrap();
        assert_eq!(parsed.accent, [12, 34, 56]);
        assert_eq!(parsed.font_size, 13.5);
        assert_eq!(parsed.line_spacing, 24.0);
        assert_eq!(parsed.text_color, Some([80, 220, 100]));
        assert_eq!(parsed.background, Some([10, 20, 30]));
    }

    #[test]
    fn partial_settings_use_defaults() {
        let parsed: Settings = rmsd_yaml::from_str("font_size: 20\n").unwrap();
        assert_eq!(parsed.font_size, 20.0);
        assert_eq!(parsed.line_spacing, 10.0);
        assert_eq!(parsed.text_color, None);
        assert_eq!(parsed.background, None);
    }

    #[test]
    fn defaults_use_20px_font_and_10px_line_spacing() {
        let defaults = Settings::default();
        assert_eq!(defaults.font_size * 4.0 / 3.0, 20.0);
        assert_eq!(defaults.line_spacing, 10.0);
    }

    #[test]
    fn finds_case_insensitive_match_ranges() {
        let blocks = |texts: &[&str]| {
            texts
                .iter()
                .map(|text| text.to_string())
                .collect::<Vec<_>>()
        };
        let ranges = |texts: &[&str], needle: &str| {
            find_all_case_insensitive(&blocks(texts), needle)
                .into_iter()
                .map(|m| (m.block, m.start, m.end))
                .collect::<Vec<_>>()
        };

        assert_eq!(ranges(&["hello wait world"], "wait"), vec![(0, 6, 10)]);
        assert_eq!(ranges(&["Waiting here"], "wait"), vec![(0, 0, 4)]);
        assert_eq!(ranges(&["nothing here"], "wait"), Vec::new());
        assert_eq!(ranges(&["héllo wáit"], "wáit"), vec![(0, 7, 12)]);
        assert_eq!(
            ranges(&["wait and wait", "wait"], "wait"),
            vec![(0, 0, 4), (0, 9, 13), (1, 0, 4)]
        );
    }
}
