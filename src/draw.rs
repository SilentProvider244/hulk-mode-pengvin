//! Retained 2D draw buffer and jailed texture registry for Kerosene's script-tick drawing
//! (`drawRect`, `drawText`, `createTexture`, `drawImage`), replayed onto `pengvin_mod::overlay::Overlay`
//! during `ModCallbacks::overlay`.
//!
//! Coordinates follow Kerosene's normalized `[0.0, 1.0]` viewport units and colors unpack as
//! `0xRRGGBBAA`, matching PengVIn's legacy `draw2d` contract.
use pengvin_mod::overlay::Overlay;
use std::{
    fs::File,
    io::{self, BufReader, Read},
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
};

const MAX_COMMANDS_PER_TICK: usize = 4096;
const MAX_TEXT_BYTES: usize = 1024;
const MAX_PATH_BYTES: usize = 1024;
const MAX_CANONICAL_PATH_BYTES: usize = 4096;
const MAX_TEXTURES: usize = 1024;
const MAX_TEXTURE_DIM: u32 = 4096;
const MAX_JPEG_SCAN_BYTES: u64 = 4 << 20;
const MAX_TEXT_SCALE: f32 = 16.0;

#[derive(Clone)]
enum Command {
    Rect {
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        rgba: u32,
    },
    Text {
        x: f32,
        y: f32,
        size: f32,
        rgba: u32,
        align: i32,
        text: Arc<str>,
    },
    Image {
        tex_id: i32,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        opacity: f32,
    },
}

struct CommandBuffers {
    staging: Vec<Command>,
    committed: Vec<Command>,
}

impl CommandBuffers {
    const fn new() -> Self {
        Self {
            staging: Vec::new(),
            committed: Vec::new(),
        }
    }
}

#[derive(Clone)]
struct TextureEntry {
    canonical: PathBuf,
    path: Arc<str>,
    width: u32,
    height: u32,
    /// The file changed: the overlay lets its copy go before the next draw.
    stale: bool,
}

struct TextureRegistry {
    entries: Vec<TextureEntry>,
}

impl TextureRegistry {
    const fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
}

pub struct DrawBuffer {
    has_committed: AtomicBool,
    commands: Mutex<CommandBuffers>,
    textures: Mutex<TextureRegistry>,
}

impl Default for DrawBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl DrawBuffer {
    pub const fn new() -> Self {
        Self {
            has_committed: AtomicBool::new(false),
            commands: Mutex::new(CommandBuffers::new()),
            textures: Mutex::new(TextureRegistry::new()),
        }
    }

    pub fn begin_tick(&self) {
        self.commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .staging
            .clear();
    }

    pub fn commit_tick(&self) {
        let mut cmds = self.commands.lock().unwrap_or_else(|e| e.into_inner());
        let CommandBuffers { staging, committed } = &mut *cmds;
        committed.clear();
        std::mem::swap(staging, committed);
        self.has_committed
            .store(!committed.is_empty(), Ordering::Release);
    }

    pub fn clear(&self) {
        {
            let mut cmds = self.commands.lock().unwrap_or_else(|e| e.into_inner());
            cmds.staging.clear();
            cmds.committed.clear();
            self.has_committed.store(false, Ordering::Release);
        }
        {
            let mut tex = self.textures.lock().unwrap_or_else(|e| e.into_inner());
            tex.entries.clear();
        }
    }

    pub fn rect(&self, x: f32, y: f32, w: f32, h: f32, rgba: u32) {
        if (rgba & 0xFF) == 0
            || !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
            || w <= 0.0
            || h <= 0.0
        {
            return;
        }
        let mut cmds = self.commands.lock().unwrap_or_else(|e| e.into_inner());
        if cmds.staging.len() < MAX_COMMANDS_PER_TICK {
            cmds.staging.push(Command::Rect { x, y, w, h, rgba });
        }
    }

    pub fn text(&self, text: &str, x: f32, y: f32, size: f32, rgba: u32, align: i32) {
        if (rgba & 0xFF) == 0
            || !x.is_finite()
            || !y.is_finite()
            || !size.is_finite()
            || size <= 0.0
        {
            return;
        }
        let truncated = truncate_utf8(text, MAX_TEXT_BYTES);
        if truncated.is_empty() {
            return;
        }
        let align = match align {
            1 | 2 => align,
            _ => 0,
        };
        let mut cmds = self.commands.lock().unwrap_or_else(|e| e.into_inner());
        if cmds.staging.len() < MAX_COMMANDS_PER_TICK {
            cmds.staging.push(Command::Text {
                x,
                y,
                size,
                rgba,
                align,
                text: Arc::from(truncated),
            });
        }
    }

    /// Resolves `raw_path` (relative to `data_dir`, or absolute inside `data_dir`), rejects `..`
    /// traversal and symlinks escaping `data_dir`, validates the image header, and returns a
    /// 1-based texture ID (or `-1` on failure).
    pub fn create_texture(&self, data_dir: &Path, raw_path: &str) -> i32 {
        if raw_path.is_empty() || raw_path.len() > MAX_PATH_BYTES || raw_path.contains('\0') {
            return -1;
        }
        let normalized = raw_path.replace('\\', "/");
        let candidate = Path::new(&normalized);
        if candidate
            .components()
            .any(|c| matches!(c, Component::ParentDir))
        {
            return -1;
        }
        let Ok(canonical_jail) = data_dir.canonicalize() else {
            return -1;
        };
        let joined = if candidate.is_absolute() {
            PathBuf::from(&normalized)
        } else {
            data_dir.join(candidate)
        };
        let Ok(canonical) = joined.canonicalize() else {
            return -1;
        };
        if !canonical.starts_with(&canonical_jail) || !canonical.is_file() {
            return -1;
        }
        let Some(canonical_str) = canonical
            .to_str()
            .filter(|s| s.len() <= MAX_CANONICAL_PATH_BYTES)
        else {
            return -1;
        };

        {
            let tex = self.textures.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = tex.entries.iter().position(|e| e.canonical == canonical) {
                return (pos + 1) as i32;
            }
            if tex.entries.len() >= MAX_TEXTURES {
                return -1;
            }
        }

        let Some((width, height)) = parse_image_dimensions(&canonical) else {
            return -1;
        };

        let mut tex = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pos) = tex.entries.iter().position(|e| e.canonical == canonical) {
            return (pos + 1) as i32;
        }
        if tex.entries.len() >= MAX_TEXTURES {
            return -1;
        }
        let path = Arc::<str>::from(canonical_str);
        tex.entries.push(TextureEntry {
            canonical,
            path,
            width,
            height,
            stale: false,
        });
        tex.entries.len() as i32
    }

    /// ViceHook's `releaseTexture`: the id stays, its file is read again when next drawn.
    pub fn release_texture(&self, tex_id: i32) {
        let Some(idx) = tex_id.checked_sub(1).and_then(|i| usize::try_from(i).ok()) else {
            return;
        };
        let canonical = {
            let mut tex = self.textures.lock().unwrap_or_else(|e| e.into_inner());
            let Some(entry) = tex.entries.get_mut(idx) else {
                return;
            };
            entry.stale = true;
            entry.canonical.clone()
        };
        if let Some((width, height)) = parse_image_dimensions(&canonical) {
            let mut tex = self.textures.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(entry) = tex.entries.get_mut(idx) {
                entry.width = width;
                entry.height = height;
            }
        }
    }

    fn take_stale(&self) -> Vec<Arc<str>> {
        let mut tex = self.textures.lock().unwrap_or_else(|e| e.into_inner());
        tex.entries
            .iter_mut()
            .filter_map(|e| std::mem::take(&mut e.stale).then(|| Arc::clone(&e.path)))
            .collect()
    }

    pub fn draw_image(&self, tex_id: i32, x: f32, y: f32, w: f32, h: f32, opacity: f32) {
        if tex_id <= 0
            || !x.is_finite()
            || !y.is_finite()
            || !w.is_finite()
            || !h.is_finite()
            || !opacity.is_finite()
            || w <= 0.0
            || opacity <= 0.0
        {
            return;
        }
        let opacity = opacity.clamp(0.0, 1.0);
        let mut cmds = self.commands.lock().unwrap_or_else(|e| e.into_inner());
        if cmds.staging.len() < MAX_COMMANDS_PER_TICK {
            cmds.staging.push(Command::Image {
                tex_id,
                x,
                y,
                w,
                h,
                opacity,
            });
        }
    }

    fn lookup_texture(&self, tex_id: i32) -> Option<TextureEntry> {
        let idx = usize::try_from(tex_id.checked_sub(1)?).ok()?;
        self.textures
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entries
            .get(idx)
            .cloned()
    }

    pub fn render(&self, surface: &Overlay) {
        let vw = surface.width;
        let vh = surface.height;
        if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
            return;
        }
        if !self.has_committed.load(Ordering::Acquire) {
            return;
        }
        for path in self.take_stale() {
            surface.image_release(&path);
        }
        let snapshot = self
            .commands
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .committed
            .clone();
        // Per text size: the overlay's scale, and how far down the text goes.
        let mut sizes: Vec<(f32, f32, f32)> = Vec::new();
        for cmd in snapshot {
            match cmd {
                Command::Rect { x, y, w, h, rgba } => {
                    surface.rect(x * vw, y * vh, w * vw, h * vh, unpack_rgba(rgba), 0.0);
                }
                Command::Text {
                    x,
                    y,
                    size,
                    rgba,
                    align,
                    text,
                } => {
                    let (scale, drop) = match sizes.iter().find(|known| known.0 == size) {
                        Some(&(_, scale, drop)) => (scale, drop),
                        None => {
                            let scale = text_scale(surface, size);
                            let drop = text_drop(surface, size, scale);
                            sizes.push((size, scale, drop));
                            (scale, drop)
                        }
                    };
                    surface.text(x * vw, y * vh + drop, &text, scale, unpack_rgba(rgba), align);
                }
                Command::Image {
                    tex_id,
                    x,
                    y,
                    w,
                    h,
                    opacity,
                } => {
                    let Some(entry) = self.lookup_texture(tex_id) else {
                        continue;
                    };
                    let pw = w * vw;
                    let ph = if h <= 0.0 {
                        pw * (entry.height as f32 / entry.width as f32)
                    } else {
                        h * vh
                    };
                    let _ = surface.image(&entry.path, x * vw, y * vh, pw, ph, [1.0, 1.0, 1.0, opacity]);
                }
            }
        }
    }
}

pub fn unpack_rgba(rgba: u32) -> [f32; 4] {
    [
        ((rgba >> 24) & 0xFF) as f32 / 255.0,
        ((rgba >> 16) & 0xFF) as f32 / 255.0,
        ((rgba >> 8) & 0xFF) as f32 / 255.0,
        (rgba & 0xFF) as f32 / 255.0,
    ]
}

const SAMPLE: &str = "The quick brown fox jumps over the lazy dog";
const SAMPLE_EM: f32 = 20.764;
/// ViceHook's `y` is the top of Segoe UI's line, whose baseline is this many em below it.
const SEGOE_BASELINE_EM: f32 = 1.079;
/// The overlay's `y` is the top of its brackets, and its line ends under the tail of a 'g'.
/// Above the baseline is this share of that line, within half a pixel at every size it draws.
const OVERLAY_ASCENT_SHARE: f32 = 0.78;

/// How far to move text of `size` down, in pixels, for its baseline to be where ViceHook draws it:
/// Kerosene centres its rows' capitals by Segoe UI's baseline.
fn text_drop(surface: &Overlay, size: f32, scale: f32) -> f32 {
    let (_, line) = surface.measure(SAMPLE, scale);
    let line = if line.is_finite() { line.max(0.0) } else { 0.0 };
    SEGOE_BASELINE_EM * size * surface.height - OVERLAY_ASCENT_SHARE * line
}

fn text_scale(surface: &Overlay, size: f32) -> f32 {
    let want = SAMPLE_EM * size * surface.height;
    let mut scale = (size * surface.height / 16.0).clamp(0.25, MAX_TEXT_SCALE);
    let mut best = (f32::INFINITY, scale);
    for _ in 0..4 {
        let (width, _) = surface.measure(SAMPLE, scale);
        if !width.is_finite() || width <= 0.0 {
            break;
        }
        let miss = (width - want).abs();
        if miss < best.0 {
            best = (miss, scale);
        }
        scale = (scale * want / width).clamp(0.25, MAX_TEXT_SCALE);
    }
    best.1
}

fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn parse_image_dimensions(path: &Path) -> Option<(u32, u32)> {
    let mut file = File::open(path).ok()?;
    let mut header = [0_u8; 32];
    let mut n = 0;
    while n < header.len() {
        match file.read(&mut header[n..]) {
            Ok(0) => break,
            Ok(read) => n += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    let prefix = &header[..n];
    let (width, height) = if prefix.starts_with(b"\x89PNG\r\n\x1a\n") {
        parse_png_dimensions(prefix)?
    } else if prefix.starts_with(&[0xFF, 0xD8]) {
        let chained = io::Cursor::new(prefix).chain(file.take(MAX_JPEG_SCAN_BYTES));
        parse_jpeg_dimensions(BufReader::new(chained))?
    } else if prefix.starts_with(b"BM") {
        parse_bmp_dimensions(prefix)?
    } else if prefix.starts_with(b"GIF87a") || prefix.starts_with(b"GIF89a") {
        parse_gif_dimensions(prefix)?
    } else if prefix.len() >= 12 && &prefix[0..4] == b"RIFF" && &prefix[8..12] == b"WEBP" {
        parse_webp_dimensions(prefix)?
    } else {
        return None;
    };

    if !(1..=MAX_TEXTURE_DIM).contains(&width) || !(1..=MAX_TEXTURE_DIM).contains(&height) {
        return None;
    }
    Some((width, height))
}

fn parse_png_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 24 {
        return None;
    }
    let ihdr_len = u32::from_be_bytes([b[8], b[9], b[10], b[11]]);
    if ihdr_len != 13 || &b[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([b[16], b[17], b[18], b[19]]);
    let height = u32::from_be_bytes([b[20], b[21], b[22], b[23]]);
    Some((width, height))
}

fn parse_jpeg_dimensions(mut reader: impl Read) -> Option<(u32, u32)> {
    let mut soi = [0_u8; 2];
    reader.read_exact(&mut soi).ok()?;
    if soi != [0xFF, 0xD8] {
        return None;
    }
    loop {
        let mut byte = [0_u8; 1];
        reader.read_exact(&mut byte).ok()?;
        if byte[0] != 0xFF {
            return None;
        }
        let marker = loop {
            reader.read_exact(&mut byte).ok()?;
            if byte[0] != 0xFF {
                break byte[0];
            }
        };
        match marker {
            0x00 | 0xD9 | 0xDA => return None,
            0x01 | 0xD0..=0xD8 => continue,
            _ => {}
        }
        let mut len_bytes = [0_u8; 2];
        reader.read_exact(&mut len_bytes).ok()?;
        let seg_len = usize::from(u16::from_be_bytes(len_bytes));
        if seg_len < 2 {
            return None;
        }
        let payload_len = seg_len - 2;
        if matches!(marker, 0xC0..=0xC2) {
            if payload_len < 5 {
                return None;
            }
            let mut sof = [0_u8; 5];
            reader.read_exact(&mut sof).ok()?;
            let tail = (payload_len - 5) as u64;
            if tail > 0 {
                let skipped = io::copy(&mut (&mut reader).take(tail), &mut io::sink()).ok()?;
                if skipped != tail {
                    return None;
                }
            }
            let height = u32::from(u16::from_be_bytes([sof[1], sof[2]]));
            let width = u32::from(u16::from_be_bytes([sof[3], sof[4]]));
            return Some((width, height));
        }
        let want = payload_len as u64;
        let skipped = io::copy(&mut (&mut reader).take(want), &mut io::sink()).ok()?;
        if skipped != want {
            return None;
        }
    }
}

fn parse_bmp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 22 {
        return None;
    }
    let dib_size = u32::from_le_bytes([b[14], b[15], b[16], b[17]]);
    if dib_size == 12 {
        let width = u32::from(u16::from_le_bytes([b[18], b[19]]));
        let height = u32::from(u16::from_le_bytes([b[20], b[21]]));
        return Some((width, height));
    }
    if b.len() < 26 || (dib_size < 40 && dib_size != 16) {
        return None;
    }
    let raw_w = i32::from_le_bytes([b[18], b[19], b[20], b[21]]);
    let raw_h = i32::from_le_bytes([b[22], b[23], b[24], b[25]]);
    if raw_w <= 0 || raw_h == 0 {
        return None;
    }
    let width = u32::try_from(raw_w).ok()?;
    let height = raw_h.unsigned_abs();
    Some((width, height))
}

fn parse_gif_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 10 {
        return None;
    }
    let width = u32::from(u16::from_le_bytes([b[6], b[7]]));
    let height = u32::from(u16::from_le_bytes([b[8], b[9]]));
    Some((width, height))
}

fn parse_webp_dimensions(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() < 20 {
        return None;
    }
    let chunk = &b[12..16];
    let chunk_len = u32::from_le_bytes([b[16], b[17], b[18], b[19]]);
    match chunk {
        b"VP8 " => {
            if b.len() < 30 || chunk_len < 10 {
                return None;
            }
            if (b[20] & 1) != 0 || b[23..26] != [0x9D, 0x01, 0x2A] {
                return None;
            }
            let width = u32::from(u16::from_le_bytes([b[26], b[27]]) & 0x3FFF);
            let height = u32::from(u16::from_le_bytes([b[28], b[29]]) & 0x3FFF);
            Some((width, height))
        }
        b"VP8L" => {
            if b.len() < 25 || chunk_len < 5 || b[20] != 0x2F {
                return None;
            }
            let bits = u32::from_le_bytes([b[21], b[22], b[23], b[24]]);
            if (bits >> 29) != 0 {
                return None;
            }
            let width = (bits & 0x3FFF) + 1;
            let height = ((bits >> 14) & 0x3FFF) + 1;
            Some((width, height))
        }
        b"VP8X" => {
            if b.len() < 30 || chunk_len < 10 {
                return None;
            }
            let width = (u32::from(b[24]) | (u32::from(b[25]) << 8) | (u32::from(b[26]) << 16)) + 1;
            let height =
                (u32::from(b[27]) | (u32::from(b[28]) << 8) | (u32::from(b[29]) << 16)) + 1;
            Some((width, height))
        }
        _ => None,
    }
}

static DRAW: DrawBuffer = DrawBuffer::new();

pub fn begin_tick() {
    DRAW.begin_tick();
}

pub fn commit_tick() {
    DRAW.commit_tick();
}

pub fn clear() {
    DRAW.clear();
}

pub fn rect(x: f32, y: f32, w: f32, h: f32, rgba: u32) {
    DRAW.rect(x, y, w, h, rgba);
}

pub fn text(text: &str, x: f32, y: f32, size: f32, rgba: u32, align: i32) {
    DRAW.text(text, x, y, size, rgba, align);
}

pub fn release_texture(tex_id: i32) {
    DRAW.release_texture(tex_id);
}

pub fn create_texture(data_dir: &Path, raw_path: &str) -> i32 {
    DRAW.create_texture(data_dir, raw_path)
}

pub fn draw_image(tex_id: i32, x: f32, y: f32, w: f32, h: f32, opacity: f32) {
    DRAW.draw_image(tex_id, x, y, w, h, opacity);
}

pub fn render(surface: &Overlay) {
    DRAW.render(surface);
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
mod tests {
    use super::*;
    use pengvin_mod::overlay::{MeshVertex, Utf8};

    #[derive(Debug, Default)]
    struct Recorded {
        rects: Vec<(f32, f32, f32, f32, [f32; 4], f32)>,
        texts: Vec<(f32, f32, String, f32, [f32; 4], i32)>,
        images: Vec<(String, f32, f32, f32, f32, [f32; 4])>,
        /// The height `measure` gives for any text.
        line: f32,
    }

    unsafe extern "C" fn rec_rect(
        ctx: usize,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        radius: f32,
    ) {
        let rec = unsafe { &mut *(ctx as *mut Recorded) };
        rec.rects.push((x, y, w, h, [r, g, b, a], radius));
    }

    unsafe extern "C" fn rec_text(
        ctx: usize,
        x: f32,
        y: f32,
        text: Utf8,
        scale: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        align: i32,
    ) {
        let rec = unsafe { &mut *(ctx as *mut Recorded) };
        let s = unsafe { text.text(4096) }.unwrap_or("").to_owned();
        rec.texts.push((x, y, s, scale, [r, g, b, a], align));
    }

    unsafe extern "C" fn rec_image(
        ctx: usize,
        path: Utf8,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
    ) -> i32 {
        let rec = unsafe { &mut *(ctx as *mut Recorded) };
        let s = unsafe { path.text(4096) }.unwrap_or("").to_owned();
        rec.images.push((s, x, y, w, h, [r, g, b, a]));
        1
    }

    unsafe extern "C" fn noop_outline(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    unsafe extern "C" fn noop_shape(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    unsafe extern "C" fn rec_measure(ctx: usize, _: Utf8, _: f32, _: *mut f32, h: *mut f32) {
        let rec = unsafe { &*(ctx as *const Recorded) };
        unsafe { *h = rec.line };
    }
    unsafe extern "C" fn noop_clip(_: usize, _: f32, _: f32, _: f32, _: f32) {}
    unsafe extern "C" fn noop_pop(_: usize) {}
    unsafe extern "C" fn noop_canvas_create(_: usize, _: u32, _: u32) -> u32 {
        0
    }
    unsafe extern "C" fn noop_canvas_update(_: usize, _: u32, _: *const u8, _: usize, _: u32) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_draw(
        _: usize,
        _: u32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_destroy(_: usize, _: u32) {}
    unsafe extern "C" fn noop_image_release(_: usize, _: Utf8) -> i32 {
        0
    }
    unsafe extern "C" fn noop_image_load_mem(
        _: usize,
        _: u64,
        _: *const u8,
        _: usize,
        _: *mut u32,
        _: *mut u32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_image_draw_mem(
        _: usize,
        _: u64,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: i32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_image_release_mem(_: usize, _: u64) -> i32 {
        0
    }
    unsafe extern "C" fn noop_canvas_update_rect(
        _: usize,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: u32,
        _: *const u8,
        _: usize,
        _: u32,
    ) -> i32 {
        0
    }
    unsafe extern "C" fn noop_circle(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    unsafe extern "C" fn noop_triangle(
        _: usize,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
        _: f32,
    ) {
    }
    unsafe extern "C" fn noop_gradient(_: usize, _: f32, _: f32, _: f32, _: f32, _: *const [f32; 4]) {}
    unsafe extern "C" fn noop_mesh(
        _: usize,
        _: u32,
        _: *const MeshVertex,
        _: usize,
        _: *const u32,
        _: usize,
    ) {
    }

    fn mock_overlay(rec: &mut Recorded, width: f32, height: f32) -> Overlay {
        Overlay {
            size: size_of::<Overlay>() as u32,
            ctx: std::ptr::from_mut(rec) as usize,
            width,
            height,
            rect: rec_rect,
            outline: noop_outline,
            line: noop_shape,
            text: rec_text,
            measure: rec_measure,
            image: rec_image,
            push_clip: noop_clip,
            pop_clip: noop_pop,
            canvas_create: noop_canvas_create,
            canvas_update: noop_canvas_update,
            canvas_draw: noop_canvas_draw,
            canvas_destroy: noop_canvas_destroy,
            image_add: rec_image,
            image_release: noop_image_release,
            image_load_memory: noop_image_load_mem,
            image_draw_memory: noop_image_draw_mem,
            image_release_memory: noop_image_release_mem,
            canvas_update_rect: noop_canvas_update_rect,
            canvas_draw_add: noop_canvas_draw,
            circle: noop_circle,
            triangle: noop_triangle,
            rect_gradient: noop_gradient,
            draw_mesh: noop_mesh,
        }
    }

    fn minimal_png(width: u32, height: u32) -> Vec<u8> {
        let mut out = Vec::with_capacity(24);
        out.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        out.extend_from_slice(&13u32.to_be_bytes());
        out.extend_from_slice(b"IHDR");
        out.extend_from_slice(&width.to_be_bytes());
        out.extend_from_slice(&height.to_be_bytes());
        out
    }

    #[test]
    fn text_sits_on_the_baseline_segoe_ui_gives_it_at_every_size() {
        // The overlay's line height and its height above the baseline for Kerosene's text sizes,
        // from its atlases at 1000, 1333 and 2000 thousandths of a 1080-row picture.
        let cases = [
            (720.0_f32, 0.022_f32, 17.0_f32, 13.0_f32),
            (720.0, 0.018, 14.0, 11.0),
            (720.0, 0.0135, 8.0, 6.0),
            (1080.0, 0.018, 20.0, 16.0),
            (1080.0, 0.0135, 15.0, 12.0),
            (1440.0, 0.022, 31.0, 24.0),
            (1440.0, 0.018, 26.0, 20.0),
            (1440.0, 0.015, 22.0, 17.0),
            (1440.0, 0.0135, 20.0, 16.0),
        ];
        for (rows, size, line, ascent) in cases {
            let buf = DrawBuffer::new();
            buf.begin_tick();
            buf.text("Player", 0.1, 0.25, size, 0xFFFF_FFFF, 0);
            buf.commit_tick();
            let mut rec = Recorded {
                line,
                ..Recorded::default()
            };
            let overlay = mock_overlay(&mut rec, rows * 16.0 / 9.0, rows);
            buf.render(&overlay);

            let baseline = rec.texts[0].1 + ascent;
            let segoe = (0.25 + 1.079 * size) * rows;
            assert!(
                (baseline - segoe).abs() <= 0.5,
                "{rows} rows, size {size}: baseline at {baseline} px, Segoe UI's at {segoe} px"
            );
        }
    }

    #[test]
    fn unpacks_rrggbbaa_colors() {
        assert_eq!(unpack_rgba(0xFF80_00CC), [1.0, 128.0 / 255.0, 0.0, 204.0 / 255.0]);
    }

    #[test]
    fn replays_committed_commands_and_jails_textures() {
        let root = std::env::temp_dir().join(format!("kerosene-draw-test-{}", std::process::id()));
        let jail = root.join("data");
        let outside = root.join("secret.png");
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(jail.join("sub")).unwrap();
        std::fs::write(jail.join("sub/banner.png"), minimal_png(200, 100)).unwrap();
        std::fs::write(&outside, minimal_png(64, 64)).unwrap();

        let buf = DrawBuffer::new();
        assert_eq!(buf.create_texture(&jail, "../secret.png"), -1);
        assert_eq!(buf.create_texture(&jail, outside.to_str().unwrap()), -1);
        let id = buf.create_texture(&jail, r"sub\banner.png");
        assert_eq!(id, 1);
        assert_eq!(buf.create_texture(&jail, "sub/banner.png"), 1, "deduplicated");
        assert!(buf.take_stale().is_empty());
        for unknown in [i32::MIN, -1, 0, 99] {
            buf.release_texture(unknown);
        }
        assert!(buf.take_stale().is_empty(), "an unknown id releases nothing");
        buf.release_texture(id);
        assert_eq!(buf.take_stale().len(), 1, "a rewritten file is read again");
        assert!(buf.take_stale().is_empty(), "only once");

        buf.begin_tick();
        buf.rect(0.1, 0.2, 0.3, 0.4, 0xFF00_0080);
        buf.text("Hello", 0.5, 0.25, 0.02, 0x00FF_00FF, 1);
        buf.draw_image(id, 0.2, 0.1, 0.25, 0.0, 0.75);
        // Not yet committed: renders nothing.
        let mut rec = Recorded::default();
        let overlay = mock_overlay(&mut rec, 1000.0, 800.0);
        buf.render(&overlay);
        assert!(rec.rects.is_empty() && rec.texts.is_empty() && rec.images.is_empty());

        buf.commit_tick();
        let mut rec = Recorded::default();
        let overlay = mock_overlay(&mut rec, 1000.0, 800.0);
        buf.render(&overlay);

        assert_eq!(rec.rects.len(), 1);
        assert_eq!(
            rec.rects[0],
            (100.0, 160.0, 300.0, 320.0, [1.0, 0.0, 0.0, 128.0 / 255.0], 0.0)
        );
        assert_eq!(rec.texts.len(), 1);
        assert_eq!(rec.texts[0].0, 500.0);
        // Moved down to Segoe UI's baseline: the mock's line is 0 px tall.
        assert_eq!(rec.texts[0].1, 200.0 + 1.079 * 0.02 * 800.0);
        assert_eq!(rec.texts[0].2, "Hello");
        assert!((rec.texts[0].3 - 1.0).abs() < 1e-6, "0.02 * 800 / 16 == 1.0");
        assert_eq!(rec.texts[0].5, 1);
        assert_eq!(rec.images.len(), 1);
        assert_eq!((rec.images[0].1, rec.images[0].2), (200.0, 80.0));
        assert_eq!((rec.images[0].3, rec.images[0].4), (250.0, 125.0), "aspect preserved for h <= 0");
        assert_eq!(rec.images[0].5, [1.0, 1.0, 1.0, 0.75]);

        // Rewriting a texture with different dimensions and releasing refreshes its aspect ratio.
        std::fs::write(jail.join("sub/banner.png"), minimal_png(100, 200)).unwrap();
        buf.release_texture(id);
        let mut rec2 = Recorded::default();
        let overlay2 = mock_overlay(&mut rec2, 1000.0, 800.0);
        buf.render(&overlay2);
        assert_eq!(rec2.images.len(), 1);
        assert_eq!((rec2.images[0].3, rec2.images[0].4), (250.0, 500.0), "updated aspect after release");

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn texture_registry_holds_default_theme_plus_vehicle_pictures() {
        let root = std::env::temp_dir().join(format!("kerosene-draw-cap-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let png = minimal_png(8, 8);
        let buf = DrawBuffer::new();
        for i in 1..=265 {
            let name = format!("t{i}.png");
            std::fs::write(root.join(&name), &png).unwrap();
            assert_eq!(buf.create_texture(&root, &name), i);
        }
        let _ = std::fs::remove_dir_all(&root);
    }
}
