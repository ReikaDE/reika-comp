// SPDX-FileCopyrightText: 2026 ReikaDE contributors
// SPDX-License-Identifier: GPL-3.0-or-later

//! Cursor images: named cursors (cursor-shape-v1, the compositor's own frame
//! cursors) from an XCursor theme, with a built-in arrow when no theme is
//! installed.
//!
//! XCursor pixels are little-endian ARGB: the file's byte order, which the
//! `xcursor` crate calls `pixels_rgba`, uploaded as `Argb8888`. (The previous
//! attempt uploaded them as `Abgr8888` and red cursors came out blue.)

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use smithay::{
    backend::{
        allocator::Fourcc,
        renderer::{
            ImportMem,
            element::{Element, Id, Kind, RenderElement, UnderlyingStorage},
            gles::{GlesError, GlesFrame, GlesRenderer, GlesTexture},
            utils::CommitCounter,
        },
    },
    input::pointer::CursorIcon,
    utils::{Buffer, Physical, Point, Rectangle, Scale, Size, Transform, user_data::UserDataMap},
};

/// One cursor image at one size.
pub struct CursorImage {
    pub width: u32,
    pub height: u32,
    pub xhot: u32,
    pub yhot: u32,
    /// Nominal size the image was drawn for.
    pub nominal: u32,
    /// Little-endian ARGB, premultiplied, as in XCursor files.
    pub argb: Vec<u8>,
}

struct Loaded {
    id: Id,
    texture: GlesTexture,
    texture_size: Size<i32, Buffer>,
    /// Hotspot and size in device pixels.
    hotspot: Point<f64, Physical>,
    size: Size<i32, Physical>,
}

pub struct Cursors {
    pub theme: String,
    pub size: u32,
    search: Vec<PathBuf>,
    /// Loaded textures by icon and device size.
    cache: HashMap<(CursorIcon, u32), Option<Loaded>>,
}

impl Cursors {
    /// `only` replaces the standard XCursor search path (tests, so results do
    /// not depend on the themes installed).
    pub fn new(theme: Option<String>, size: Option<u32>, only: Option<PathBuf>) -> Cursors {
        let env = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        let theme = theme
            .or_else(|| env("XCURSOR_THEME"))
            .unwrap_or_else(|| "default".into());
        let size = size
            .or_else(|| env("XCURSOR_SIZE").and_then(|s| s.parse().ok()))
            .unwrap_or(24);
        let mut search: Vec<PathBuf> = Vec::new();
        match (only, env("XCURSOR_PATH")) {
            (Some(dir), _) => search.push(dir),
            (None, Some(path)) => search.extend(std::env::split_paths(&path)),
            (None, None) => {
                if let Some(home) = env("HOME") {
                    search.push(Path::new(&home).join(".local/share/icons"));
                    search.push(Path::new(&home).join(".icons"));
                }
                let data = env("XDG_DATA_DIRS").unwrap_or_else(|| "/usr/local/share:/usr/share".into());
                search.extend(std::env::split_paths(&data).map(|d| d.join("icons")));
                search.push("/usr/share/pixmaps".into());
            }
        }
        tracing::info!(theme, size, "cursor theme");
        Cursors {
            theme,
            size,
            search,
            cache: HashMap::new(),
        }
    }

    /// The cursor file for an icon in a theme or the themes it inherits.
    fn find(&self, theme: &str, names: &[&str], depth: u32) -> Option<PathBuf> {
        for dir in &self.search {
            for name in names {
                let path = dir.join(theme).join("cursors").join(name);
                if path.is_file() {
                    return Some(path);
                }
            }
        }
        if depth > 4 {
            return None;
        }
        for dir in &self.search {
            let Ok(index) = std::fs::read_to_string(dir.join(theme).join("index.theme")) else {
                continue;
            };
            let inherits = index
                .lines()
                .find_map(|l| l.strip_prefix("Inherits"))
                .map(|l| l.trim_start_matches([' ', '=']));
            for parent in inherits
                .into_iter()
                .flat_map(|l| l.split([',', ';']))
                .map(str::trim)
            {
                if !parent.is_empty()
                    && parent != theme
                    && let Some(path) = self.find(parent, names, depth + 1)
                {
                    return Some(path);
                }
            }
        }
        None
    }

    fn load_images(&self, icon: CursorIcon) -> Option<Vec<CursorImage>> {
        let mut names = vec![icon.name()];
        names.extend(icon.alt_names());
        let path = self
            .find(&self.theme, &names, 0)
            .or_else(|| self.find("default", &names, 0))?;
        let bytes = std::fs::read(&path).ok()?;
        let images = xcursor::parser::parse_xcursor(&bytes)?;
        Some(
            images
                .into_iter()
                .map(|i| CursorImage {
                    width: i.width,
                    height: i.height,
                    xhot: i.xhot,
                    yhot: i.yhot,
                    nominal: i.size,
                    argb: i.pixels_rgba,
                })
                .collect(),
        )
    }

    /// The default cursor's image at the nominal size (for the X11 root window).
    pub fn default_image(&self) -> Option<CursorImage> {
        let images = self.load_images(CursorIcon::Default).filter(|i| !i.is_empty());
        let Some(mut images) = images else {
            return Some(builtin_arrow(self.size));
        };
        let best = (0..images.len()).min_by_key(|&i| images[i].nominal.abs_diff(self.size))?;
        Some(images.swap_remove(best))
    }

    /// The render element for a cursor with its hotspot at `pointer` (device pixels).
    pub fn element(
        &mut self,
        renderer: &mut GlesRenderer,
        icon: CursorIcon,
        pointer: Point<f64, Physical>,
        scale: f64,
    ) -> Option<CursorElement> {
        let device = (self.size as f64 * scale).round() as u32;
        if !self.cache.contains_key(&(icon, device)) {
            let images = self.load_images(icon).filter(|i| !i.is_empty());
            let images = match images {
                Some(images) => images,
                None if icon != CursorIcon::Default => {
                    // Unknown shape: the default cursor rather than none.
                    return self.element(renderer, CursorIcon::Default, pointer, scale);
                }
                None => vec![builtin_arrow(device)],
            };
            let loaded = upload(renderer, &images, device);
            self.cache.insert((icon, device), loaded);
        }
        let loaded = self.cache.get(&(icon, device))?.as_ref()?;
        // Whole device pixels: a cursor between pixels is resampled and blurs.
        let at = Point::<i32, Physical>::from((
            (pointer.x - loaded.hotspot.x).round() as i32,
            (pointer.y - loaded.hotspot.y).round() as i32,
        ));
        Some(CursorElement {
            id: loaded.id.clone(),
            texture: loaded.texture.clone(),
            texture_size: loaded.texture_size,
            geometry: Rectangle::new(at, loaded.size),
        })
    }
}

/// Picks the image nearest the device size (preferring larger) and uploads
/// it. An image within a quarter of the device size is shown at its own
/// pixel size, so it stays crisp (a theme with 24, 36, 48, and 60 px images
/// has one for every common scale); a farther one is scaled to the device
/// size rather than shown far too small or large.
fn upload(renderer: &mut GlesRenderer, images: &[CursorImage], device: u32) -> Option<Loaded> {
    let image = images
        .iter()
        .min_by_key(|i| (i.nominal.abs_diff(device), i.nominal < device))
        .expect("at least one image");
    let texture = renderer
        .import_memory(
            &image.argb,
            Fourcc::Argb8888,
            (image.width as i32, image.height as i32).into(),
            false,
        )
        .map_err(|e| tracing::warn!("cursor upload: {e:?}"))
        .ok()?;
    let nominal = image.nominal.max(1);
    let k = if nominal.abs_diff(device) * 4 <= device {
        1.0
    } else {
        device as f64 / nominal as f64
    };
    Some(Loaded {
        id: Id::new(),
        texture,
        texture_size: (image.width as i32, image.height as i32).into(),
        hotspot: (image.xhot as f64 * k, image.yhot as f64 * k).into(),
        size: (
            (image.width as f64 * k).round() as i32,
            (image.height as f64 * k).round() as i32,
        )
            .into(),
    })
}

/// A cursor image at whole device pixels (`Kind::Cursor`, so the DRM
/// compositor may put it on a cursor plane).
#[derive(Debug, Clone)]
pub struct CursorElement {
    id: Id,
    texture: GlesTexture,
    texture_size: Size<i32, Buffer>,
    geometry: Rectangle<i32, Physical>,
}

impl CursorElement {
    pub fn geometry(&self) -> Rectangle<i32, Physical> {
        self.geometry
    }
}

impl Element for CursorElement {
    fn id(&self) -> &Id {
        &self.id
    }

    fn current_commit(&self) -> CommitCounter {
        CommitCounter::default()
    }

    fn src(&self) -> Rectangle<f64, Buffer> {
        Rectangle::from_size(self.texture_size.to_f64())
    }

    fn geometry(&self, _scale: Scale<f64>) -> Rectangle<i32, Physical> {
        self.geometry
    }

    fn kind(&self) -> Kind {
        Kind::Cursor
    }
}

impl RenderElement<GlesRenderer> for CursorElement {
    fn draw(
        &self,
        frame: &mut GlesFrame<'_, '_>,
        src: Rectangle<f64, Buffer>,
        dst: Rectangle<i32, Physical>,
        damage: &[Rectangle<i32, Physical>],
        opaque_regions: &[Rectangle<i32, Physical>],
        _cache: Option<&UserDataMap>,
    ) -> Result<(), GlesError> {
        frame.render_texture_from_to(
            &self.texture,
            src,
            dst,
            damage,
            opaque_regions,
            Transform::Normal,
            1.0,
            None,
            &[],
        )
    }

    fn underlying_storage(&self, _renderer: &mut GlesRenderer) -> Option<UnderlyingStorage<'_>> {
        None
    }
}

/// A plain arrow for systems without a cursor theme: white with a dark outline.
fn builtin_arrow(size: u32) -> CursorImage {
    use tiny_skia::{FillRule, Paint, PathBuilder, Pixmap, Stroke, Transform};
    let size = size.max(8);
    let mut pixmap = Pixmap::new(size, size).expect("cursor pixmap");
    let s = size as f32 / 24.0;
    let mut pb = PathBuilder::new();
    pb.move_to(2.0, 1.5);
    pb.line_to(2.0, 18.0);
    pb.line_to(6.5, 14.0);
    pb.line_to(9.5, 21.0);
    pb.line_to(12.5, 19.8);
    pb.line_to(9.6, 13.0);
    pb.line_to(15.5, 13.0);
    pb.close();
    let path = pb.finish().expect("arrow");
    let mut paint = Paint {
        anti_alias: true,
        ..Paint::default()
    };
    paint.set_color_rgba8(255, 255, 255, 255);
    pixmap.fill_path(
        &path,
        &paint,
        FillRule::Winding,
        Transform::from_scale(s, s),
        None,
    );
    paint.set_color_rgba8(20, 20, 30, 255);
    pixmap.stroke_path(
        &path,
        &paint,
        &Stroke {
            width: 1.2,
            ..Stroke::default()
        },
        Transform::from_scale(s, s),
        None,
    );
    // tiny-skia is premultiplied RGBA; XCursor order is B, G, R, A in memory.
    let argb = pixmap
        .data()
        .as_chunks::<4>()
        .0
        .iter()
        .flat_map(|p| [p[2], p[1], p[0], p[3]])
        .collect();
    CursorImage {
        width: size,
        height: size,
        xhot: (2.0 * s) as u32,
        yhot: (1.5 * s) as u32,
        nominal: size,
        argb,
    }
}
