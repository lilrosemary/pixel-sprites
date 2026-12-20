//! Rendering and caching of sprites: poses of bodies rendered into pixel art
//! sprites, kept while they're shown, so bodies of the same scene in the same
//! pose relative to the camera share one sprite.
//!
//! A sprite is rendered once, at `pixels_per_unit`, into two images: colors
//! of the body lit by white ambient light only (the sprite is lit in the
//! world) and data (see `pixel_sprite_data.gdshader`). All sprites requested
//! in a frame are rendered at once into an atlas by a pair of persistent
//! SubViewports - each body turned so the fixed camera sees it as its pose's
//! camera would. The sprites are then copied on the GPU into their own
//! textures used by their materials (Texture2DRD), nothing waits for the GPU:
//! images for picking are downloaded asynchronously.
//!
//! Without a RenderingDevice usable from the main thread (Compatibility
//! renderer, separate render thread) nothing can be copied on the GPU and
//! reading textures back stalls it, so sprites are rendered into atlas
//! pages instead: fixed-size SubViewports holding the color images above
//! the data images, which the sprites' materials read their regions of.
//! Passes fill the open page after the sprites already in it (a world
//! keeping the background; a page's first pass renders in one clearing it),
//! a full page is closed and kept while any of its sprites lives. The
//! sprites left in a mostly empty closed page are copied (on the GPU, by
//! the page viewport's canvas in a pass) into the open page, so the old one
//! is freed instead of being kept by a few long-lived sprites. A page is
//! read back only for picking, when a ray first comes near one of its
//! sprites (again after it got more sprites).
//!
//! Expired sprites go to a second level in RAM (`Settings::ram_bytes`,
//! `Settings::ram_keep_time`): their images (and shadow mesh) are kept and
//! uploaded again when the pose shows up, instead of rendering it. On the
//! GPU path the images for picking are there already; in page mode a closed
//! page is read back once when its first sprite expires (sprites of the open
//! page don't expire: they would free nothing). Restored sprites are copied
//! into the open page like moved ones.
//!
//! Each sprite also gets a shadow mesh: the pose's meshes merged into one
//! ArrayMesh, cached by the meshes alone (any camera rotation), drawn instead
//! of the body's meshes so the shadow changes with the sprite.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap};
use std::rc::{Rc, Weak};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};

use godot::builtin::RustCallable;
use godot::builtin::{Callable, Rid};
use godot::classes::base_material_3d::{ShadingMode, Transparency};
use godot::classes::camera_3d::{KeepAspect, ProjectionType};
use godot::classes::canvas_item::TextureFilter;
use godot::classes::canvas_item_material::BlendMode;
use godot::classes::environment::{AmbientSource, BgMode, ReflectionSource, ToneMapper};
use godot::classes::geometry_instance_3d::ShadowCastingSetting;
use godot::classes::image::Format;
use godot::classes::mesh::PrimitiveType;
use godot::classes::rendering_device::{DataFormat, TextureUsageBits};
use godot::classes::sub_viewport::UpdateMode;
use godot::classes::viewport::{Msaa, ScreenSpaceAa};
use godot::classes::{
    ArrayMesh, BaseMaterial3D, Camera3D, CanvasItemMaterial, ClassDb, Environment, Image, ImageTexture, Material, Mesh,
    MeshInstance3D, PointMesh, QuadMesh, RdTextureFormat, RdTextureView, RenderingDevice, RenderingServer, Shader,
    ShaderMaterial, Sprite2D, SubViewport, SurfaceTool, Texture2D, Texture2Drd, Time, World3D,
};
use godot::prelude::*;

use crate::skin::SkinSource;

pub const SPRITE_SHADER_PATH: &str = "res://addons/pixel_sprites/pixel_sprite.gdshader";

pub const DATA_SHADER_PATH: &str = "res://addons/pixel_sprites/pixel_sprite_data.gdshader";

/// Widest outline in pixels.
pub const MAX_OUTLINE_WIDTH: i32 = 3;

/// Widest per sprite outline ([member PixelSprite.outline_width]) in sprite
/// pixels (keep in sync with the shader).
pub const MAX_SPRITE_OUTLINE_WIDTH: i32 = 2;

/// Empty pixels around the body (room for the widest outline with the widest
/// sprite outline around it).
pub const MARGIN: i32 = MAX_OUTLINE_WIDTH + MAX_SPRITE_OUTLINE_WIDTH + 1;

/// Biggest size of a sprite in pixels.
const MAX_SIZE: i32 = 512;

/// Opacity of a neighbouring pixel making an empty pixel an outline (keep in
/// sync with the shader).
const OUTLINE_ALPHA: f32 = 0.5;

/// Width of the atlas in pixels (wider for a wider sprite).
const ATLAS_WIDTH: i32 = 1024;

/// Biggest height of the atlas, sprites not fitting are rendered in the next
/// frame.
const MAX_ATLAS_HEIGHT: i32 = 2048;

/// The atlas grows by this many pixels (and never shrinks), so it isn't
/// allocated again for every frame.
const ATLAS_STEP: i32 = 64;

/// Empty pixels between sprites in the atlas.
const ATLAS_GAP: i32 = 1;

/// Viewports of freed atlas pages kept for later pages (creating or
/// resizing one reallocates its render target).
const PAGE_POOL: usize = 4;

/// Size of the color (and of the data) part of an atlas page: the page is
/// twice as high plus a gap. Pages are filled by several passes.
const PAGE_WIDTH: i32 = 512;
const PAGE_HEIGHT: i32 = 512;
/// Pages one pass may fill at most (page mode; fewer once its setup took
/// `Settings::pass_budget_usec`): sprites beyond wait for the next frame's
/// pass. Many sprites appear at once when a scene starts.
const MAX_PAGES_PER_PASS: usize = 32;
const _: () = assert!(
    MAX_SIZE <= PAGE_WIDTH && MAX_SIZE <= PAGE_HEIGHT,
    "every sprite must fit a page"
);

/// A closed page whose live sprites cover less than this part of it has
/// them moved into the open page.
const MOVE_BELOW: f32 = 0.5;

/// Seconds between checks for expired sprites.
const CLEANUP_INTERVAL: f64 = 0.5;

pub type CacheRef = Rc<RefCell<SpriteCache>>;

pub type EntryRef = Rc<RefCell<Entry>>;

/// Settings of the renderer the cache and its sprites read.
#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub pixels_per_unit: f32,
    pub view_angles: i32,
    pub outline_width: i32,
    pub outline_corners: bool,
    pub outline_in_screen_pixels: bool,
    pub snap_to_pixels: bool,
    /// Seconds a sprite nobody shows is kept.
    pub keep_time: f64,
    /// Bytes the expired sprites kept in RAM may take (0: none are kept).
    pub ram_bytes: u64,
    /// Seconds after its last use a sprite is kept in RAM.
    pub ram_keep_time: f64,
    /// Nodes of these classes (and their children) aren't part of a body.
    pub excluded_classes: Vec<StringName>,
    /// Render into atlas pages even when sprites could be copied on the GPU.
    pub atlas_pages: bool,
    /// Microseconds of setup after which a pass opens no further page (page
    /// mode; 0: up to MAX_PAGES_PER_PASS).
    pub pass_budget_usec: u64,
}

/// Identifies poses with the same meshes in the same place, whatever the
/// camera.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ShadowKey {
    source: String,
    pixels_per_unit: u32,
    values: Vec<i32>,
}

/// Equal for poses rendered the same.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct PoseKey {
    shadow: ShadowKey,
    view: Vec<i32>,
}

/// Mesh making up a body in a pose.
pub struct Part {
    pub mesh: Gd<Mesh>,
    /// Relative to the body's origin.
    pub transform: Transform3D,
    pub material_override: Option<Gd<Material>>,
    /// Surface override materials (None = mesh's own).
    pub surface_materials: Vec<Option<Gd<Material>>>,
    /// Whether the mesh casts a shadow (as it was set up).
    pub casts_shadow: bool,
    /// Bind transforms of a skinned mesh's pose (see
    /// [`skin::bind_transforms`]), its `mesh` is posed by the cache.
    pub binds: Option<Vec<Transform3D>>,
    /// Blend shape weights of the mesh instance (empty: none); with any
    /// non-zero weight the cache mixes the blend shapes into the mesh.
    pub blend_weights: Vec<f32>,
}

impl Part {
    /// Whether the cache poses the mesh (skin or blend shapes).
    fn needs_posing(&self) -> bool {
        self.binds.is_some() || self.blend_weights.iter().any(|w| *w != 0.)
    }
}

impl Part {
    /// Material the surface is drawn with.
    fn material(&self, surface: i32) -> Option<Gd<Material>> {
        self.material_override
            .clone()
            .or_else(|| self.surface_materials.get(surface as usize).cloned().flatten())
            .or_else(|| self.mesh.surface_get_material(surface))
    }

    /// What the data pass draws for the surface, by its material.
    fn data_kind(&self, surface: i32) -> DataKind {
        if let Some(base) = self.material(surface).and_then(|m| m.try_cast::<BaseMaterial3D>().ok()) {
            let transparency = base.get_transparency();
            if transparency == Transparency::ALPHA || transparency == Transparency::ALPHA_DEPTH_PRE_PASS {
                return DataKind::Skip;
            }
            if base.get_shading_mode() == ShadingMode::UNSHADED {
                return DataKind::Unshaded;
            }
        }
        DataKind::Lit
    }
}

/// What a body looks like from the camera: its visible meshes relative to
/// the body's origin and the camera's rotation relative to it.
pub struct Pose {
    pub key: PoseKey,
    /// Camera's rotation in the body's space.
    pub camera_basis: Basis,
    pub parts: Vec<Part>,
}

impl Pose {
    /// `source` identifies the body (its scene), positions are rounded to
    /// pixels of given size.
    pub fn new(source: String, pixels_per_unit: f32, camera_basis: Basis, parts: Vec<Part>) -> Self {
        let mut values = Vec::new();
        for part in &parts {
            // the meshes and materials themselves: bodies of one scene may
            // wear different ones in the same place (hair, its colour,
            // equipment variants)
            let mesh = part.mesh.instance_id().to_i64();
            values.extend([mesh as i32, (mesh >> 32) as i32]);
            for surface in 0..part.mesh.get_surface_count() {
                let material = part.material(surface).map_or(0, |m| m.instance_id().to_i64());
                values.extend([material as i32, (material >> 32) as i32]);
            }
            values.push(part.casts_shadow as i32);
            append_basis(&mut values, part.transform.basis, 64.);
            let origin = part.transform.origin;
            for axis in [origin.x, origin.y, origin.z] {
                values.push((axis * pixels_per_unit).round() as i32);
            }
            for bind in part.binds.iter().flatten() {
                append_basis(&mut values, bind.basis, 64.);
                for axis in [bind.origin.x, bind.origin.y, bind.origin.z] {
                    values.push((axis * pixels_per_unit).round() as i32);
                }
            }
            values.push(part.blend_weights.len() as i32);
            values.extend(part.blend_weights.iter().map(|w| (w * 1000.).round() as i32));
        }
        let mut view = Vec::new();
        append_basis(&mut view, camera_basis, 256.);
        let shadow = ShadowKey {
            source,
            pixels_per_unit: pixels_per_unit.to_bits(),
            values,
        };
        Self {
            key: PoseKey { shadow, view },
            camera_basis,
            parts,
        }
    }
}

fn append_basis(values: &mut Vec<i32>, basis: Basis, precision: f32) {
    for axis in [basis.col_a(), basis.col_b(), basis.col_c()] {
        for v in [axis.x, axis.y, axis.z] {
            values.push((v * precision).round() as i32);
        }
    }
}

/// Rendered sprite of a pose.
pub struct Entry {
    pub is_ready: bool,
    /// Number of sprites showing it (or waiting for it).
    users: i32,
    /// Time (seconds) since nobody shows it.
    unused_since: f64,
    /// Image on the camera facing quad through the body's origin: position
    /// and size in world units, y up.
    pub rect: Rect2,
    /// Biggest distance of the body from its origin along the view.
    pub depth_range: f32,
    /// Resolution it was rendered in.
    pub pixels_per_unit: f32,
    /// Size in pixels.
    size: Vector2i,
    /// Textures of the sprite owned on the GPU path.
    color_rd: Rid,
    data_rd: Rid,
    /// Its copy in another page (the sprite was moved): sprites showing this
    /// entry switch to it. This one's images stay as they are, its page
    /// lives as long as anything holds the entry.
    pub moved_to: Option<EntryRef>,
    textures: Vec<Gd<Texture2D>>,
    /// Atlas page holding the images (page mode) and where in it.
    page: Option<PageRef>,
    /// Waiting to be or being moved to another page.
    moving: bool,
    color_origin: Vector2i,
    data_origin: Vector2i,
    /// Casts the shadow of the pose, see [`SpriteCache::shadow_mesh`].
    pub shadow_mesh: Option<Gd<ArrayMesh>>,
    /// RGBA8 pixels of the textures for picking, downloaded a few frames
    /// after the sprite is ready.
    color_image: Option<Vec<u8>>,
    data_image: Option<Vec<u8>>,
}

/// Expired sprite kept in RAM, see [`SpriteCache::store`].
struct Stored {
    rect: Rect2,
    depth_range: f32,
    pixels_per_unit: f32,
    size: Vector2i,
    /// RGBA8 pixels of the color and data images.
    color: Vec<u8>,
    data: Vec<u8>,
    shadow_mesh: Option<Gd<ArrayMesh>>,
    /// Format of the textures (GPU path).
    format: DataFormat,
    /// Place in [`RamCache::order`].
    order: (u64, u64),
    /// Bytes counted for it (not its shadow mesh, shared).
    bytes: u64,
}

/// Second level of the cache: expired sprites in RAM, least recently used
/// first out.
#[derive(Default)]
struct RamCache {
    sprites: HashMap<PoseKey, Stored>,
    /// Keys by last use (milliseconds) and a counter.
    order: BTreeMap<(u64, u64), PoseKey>,
    /// Shadow meshes held by the stored sprites: users and bytes.
    shadows: HashMap<InstanceId, (u32, u64)>,
    bytes: u64,
    counter: u64,
}

impl RamCache {
    fn insert(&mut self, key: PoseKey, mut stored: Stored, unused_since: f64) {
        self.remove(&key);
        self.counter += 1;
        stored.order = ((unused_since.max(0.) * 1000.) as u64, self.counter);
        stored.bytes = (stored.color.len() + stored.data.len()) as u64 + key_bytes(&key) * 2 + 128;
        self.bytes += stored.bytes;
        if let Some(mesh) = &stored.shadow_mesh {
            let held = self
                .shadows
                .entry(mesh.instance_id())
                .or_insert_with(|| (0, mesh_bytes(mesh)));
            if held.0 == 0 {
                self.bytes += held.1;
            }
            held.0 += 1;
        }
        self.order.insert(stored.order, key.clone());
        self.sprites.insert(key, stored);
    }

    fn remove(&mut self, key: &PoseKey) -> Option<Stored> {
        let stored = self.sprites.remove(key)?;
        self.order.remove(&stored.order);
        self.bytes -= stored.bytes;
        if let Some(mesh) = &stored.shadow_mesh
            && let Some(held) = self.shadows.get_mut(&mesh.instance_id())
        {
            held.0 -= 1;
            if held.0 == 0 {
                self.bytes -= held.1;
                self.shadows.remove(&mesh.instance_id());
            }
        }
        Some(stored)
    }

    /// Drop the sprites unused since before `oldest` (seconds), then the
    /// least recently used ones until they fit `max_bytes`. Number dropped.
    fn trim(&mut self, oldest: f64, max_bytes: u64) -> u64 {
        let oldest = (oldest.max(0.) * 1000.) as u64;
        let mut dropped = 0;
        while let Some((&(time, _), key)) = self.order.first_key_value() {
            if time >= oldest && self.bytes <= max_bytes {
                break;
            }
            let key = key.clone();
            self.remove(&key);
            dropped += 1;
        }
        dropped
    }

    fn clear(&mut self) {
        *self = Self::default();
    }
}

/// Approximate bytes of a pose key.
fn key_bytes(key: &PoseKey) -> u64 {
    (key.shadow.source.len() + (key.shadow.values.len() + key.view.len()) * 4) as u64
}

/// Approximate bytes of a mesh's vertex and index data.
fn mesh_bytes(mesh: &Gd<ArrayMesh>) -> u64 {
    (0..mesh.get_surface_count())
        .map(|i| mesh.surface_get_array_len(i) as u64 * 32 + mesh.surface_get_array_index_len(i) as u64 * 4)
        .sum()
}

impl Default for Entry {
    fn default() -> Self {
        Self {
            is_ready: false,
            users: 0,
            unused_since: 0.,
            rect: Rect2::default(),
            depth_range: 0.,
            pixels_per_unit: 0.,
            size: Vector2i::ZERO,
            color_rd: Rid::Invalid,
            data_rd: Rid::Invalid,
            moved_to: None,
            textures: Vec::new(),
            page: None,
            moving: false,
            color_origin: Vector2i::ZERO,
            data_origin: Vector2i::ZERO,
            shadow_mesh: None,
            color_image: None,
            data_image: None,
        }
    }
}

impl Entry {
    /// Set the shader parameters of this pose's images on a sprite's
    /// material (each sprite has its own: per-sprite values are material
    /// parameters, not instance uniforms, see `PixelSprite`).
    pub fn apply_to(&self, material: &mut Gd<ShaderMaterial>) {
        let [color, data] = self.textures.as_slice() else {
            return;
        };
        let rect = self.rect;
        material.set_shader_parameter("color_texture", &color.to_variant());
        material.set_shader_parameter("data_texture", &data.to_variant());
        let rect = Vector4::new(rect.position.x, rect.position.y, rect.end().x, rect.end().y);
        material.set_shader_parameter("rect", &rect.to_variant());
        material.set_shader_parameter("depth_range", &self.depth_range.to_variant());
        material.set_shader_parameter("pixels_per_unit", &self.pixels_per_unit.to_variant());
        if self.page.is_some() {
            material.set_shader_parameter("color_origin", &self.color_origin.to_variant());
            material.set_shader_parameter("data_origin", &self.data_origin.to_variant());
            material.set_shader_parameter("sprite_size", &self.size.to_variant());
        }
    }

    /// Whether the images for picking were downloaded.
    pub fn has_images(&self) -> bool {
        self.color_image.is_some() && self.data_image.is_some()
    }

    /// Radius of a sphere around the body's origin containing the quad in
    /// any rotation.
    pub fn radius(&self) -> f32 {
        let low = self.rect.position.abs().length();
        let high = self.rect.end().abs().length();
        low.max(high).max(self.depth_range)
    }

    /// Bounding box of the quad around the body's origin in any rotation.
    pub fn aabb(&self) -> Aabb {
        let extent = self.radius();
        Aabb::new(-Vector3::ONE * extent, Vector3::ONE * extent * 2.)
    }

    /// Depth (toward the camera from the body's origin) of the sprite's pixel
    /// at given point on the quad (x right, y up, relative to the origin).
    /// Pixels of an outline of given width and shape count, an outline pixel
    /// being `outline_step` world units. None where the sprite is empty or
    /// its images weren't downloaded yet.
    pub fn depth_at(
        &self,
        point: Vector2,
        outline_width: i32,
        outline_corners: bool,
        outline_step: f32,
    ) -> Option<f32> {
        if !self.has_images() {
            return None;
        }
        let reach = outline_width as f32 * outline_step;
        if !self.rect.grow(reach).contains_point(point) {
            return None;
        }
        let px = self.pixel(point);
        if self.alpha(px) > 0. {
            return Some(self.depth(px));
        }
        let mut depth: Option<f32> = None;
        for y in -outline_width..=outline_width {
            for x in -outline_width..=outline_width {
                let distance = if outline_corners {
                    x.abs().max(y.abs())
                } else {
                    x.abs() + y.abs()
                };
                if distance == 0 || distance > outline_width {
                    continue;
                }
                let other_px = self.pixel(point + Vector2::new(x as f32, -y as f32) * outline_step);
                if self.alpha(other_px) > OUTLINE_ALPHA {
                    let other = self.depth(other_px);
                    if depth.is_none_or(|d| other > d) {
                        depth = Some(other);
                    }
                }
            }
        }
        depth
    }

    /// Pixel of the images at given point on the quad.
    fn pixel(&self, point: Vector2) -> Vector2i {
        Vector2i::new(
            ((point.x - self.rect.position.x) * self.pixels_per_unit).floor() as i32,
            ((self.rect.end().y - point.y) * self.pixels_per_unit).floor() as i32,
        )
    }

    /// RGBA bytes of a pixel of an image, transparent outside.
    fn texel(&self, image: &[u8], px: Vector2i) -> [u8; 4] {
        if px.x < 0 || px.y < 0 || px.x >= self.size.x || px.y >= self.size.y {
            return [0; 4];
        }
        let i = ((px.y * self.size.x + px.x) * 4) as usize;
        image.get(i..i + 4).map_or([0; 4], |t| [t[0], t[1], t[2], t[3]])
    }

    fn alpha(&self, px: Vector2i) -> f32 {
        self.color_image
            .as_deref()
            .map_or(0., |image| self.texel(image, px)[3] as f32 / 255.)
    }

    fn depth(&self, px: Vector2i) -> f32 {
        let data = self.data_image.as_deref().map_or([0; 4], |image| self.texel(image, px));
        if data[3] as f32 / 255. > 0.5 {
            (data[2] as f32 / 255. * 2. - 1.) * self.depth_range
        } else {
            0.
        }
    }
}

/// Atlas page of the page mode: the viewport one pass rendered into, kept
/// while sprites use it (freed with the last one).
struct Page {
    viewport: Gd<SubViewport>,
    /// Gets the viewport back once the page is freed.
    pool: Rc<RefCell<Vec<Gd<SubViewport>>>>,
    /// Number of pages alive, see [`SpriteCache::stats`].
    alive: Rc<Cell<i64>>,
    /// Where the next sprites go.
    shelves: Shelves,
    /// No pass rendered into it yet: the next one clears it.
    fresh: bool,
    /// The page's pixels, read back for picking (see
    /// [`SpriteCache::ensure_images`]).
    image: Option<Gd<Image>>,
}

type PageRef = Rc<RefCell<Page>>;

impl Drop for Page {
    fn drop(&mut self) {
        self.alive.set(self.alive.get() - 1);
        if !self.viewport.is_instance_valid() {
            return;
        }
        let mut pool = self.pool.borrow_mut();
        if pool.len() < PAGE_POOL && self.viewport.is_inside_tree() {
            pool.push(self.viewport.clone());
        } else {
            self.viewport.queue_free();
        }
    }
}

/// Shelf packing of sprites into an atlas or page, filled left to right in
/// rows (shelves) as high as their highest sprite.
#[derive(Clone, Copy, Debug)]
struct Shelves {
    width: i32,
    height: i32,
    /// Top left of the next sprite in the current shelf.
    cursor: Vector2i,
    /// Height of the current shelf.
    shelf: i32,
}

impl Shelves {
    fn new(width: i32, height: i32) -> Self {
        Self {
            width,
            height,
            cursor: Vector2i::ZERO,
            shelf: 0,
        }
    }

    /// Top left pixel for a sprite of given size, None when it doesn't fit.
    fn place(&mut self, size: Vector2i) -> Option<Vector2i> {
        if size.x > self.width {
            return None;
        }
        if self.cursor.x + size.x > self.width {
            let next = Vector2i::new(0, self.cursor.y + self.shelf + ATLAS_GAP);
            if next.y + size.y > self.height {
                return None;
            }
            self.cursor = next;
            self.shelf = 0;
        }
        if self.cursor.y + size.y > self.height {
            return None;
        }
        let slot = self.cursor;
        self.cursor.x += size.x + ATLAS_GAP;
        self.shelf = self.shelf.max(size.y);
        Some(slot)
    }

    /// Size of the area used so far.
    fn used(&self) -> Vector2i {
        Vector2i::new(self.width, self.cursor.y + self.shelf)
    }
}

/// Sprite moved from a mostly empty page into the open one: its color and
/// data regions are copied in a pass.
struct Move {
    key: PoseKey,
    entry: EntryRef,
    /// Texture of the page it's in, and where.
    from: Gd<Texture2D>,
    color_origin: Vector2i,
    data_origin: Vector2i,
    size: Vector2i,
    /// Top left pixel in the page it's copied into, and which of the
    /// pass's pages that is.
    slot: Vector2i,
    page: usize,
    /// Restored from RAM (`from` holds its images): the entry itself gets
    /// the copy, it isn't replaced.
    restore: bool,
}

/// Sprite waiting for or being rendered in an atlas pass.
struct Job {
    entry: EntryRef,
    pose: Pose,
    /// Size of the sprite in pixels.
    size: Vector2i,
    /// Top left pixel of the sprite in the atlas, and which of the pass's
    /// pages it's in (page mode).
    slot: Vector2i,
    page: usize,
    /// Requested by a body in view: rendered before the others.
    urgent: bool,
}

/// What the data pass draws for a surface.
#[derive(Clone, Copy)]
enum DataKind {
    Lit = 0,
    Unshaded = 1,
    Skip = 2,
}

/// Image downloaded for picking: entry, whether it's the data image, RGBA8
/// pixels.
type Download = (Weak<RefCell<Entry>>, bool, Vec<u8>);

/// Renders and keeps sprites, owned by the renderer and shared with its
/// sprites.
pub struct SpriteCache {
    pub settings: Settings,
    /// Shader parameters set on every sprite (its look), see
    /// [`SpriteCache::set_style`].
    style: Vec<(StringName, Variant)>,
    entries: HashMap<PoseKey, EntryRef>,
    /// Shadow meshes by the poses' shadow keys, kept while something uses
    /// them.
    shadow_meshes: HashMap<ShadowKey, Option<Gd<ArrayMesh>>>,
    /// Arrays of skinned meshes by the meshes' instance IDs.
    skin_sources: HashMap<InstanceId, Rc<SkinSource>>,
    /// Posed skinned meshes by the poses' shadow keys and part index, kept
    /// while something uses them.
    posed_meshes: HashMap<(ShadowKey, usize), Gd<ArrayMesh>>,
    sprite_shader: Gd<Shader>,
    /// Materials of the sprites, see [`SpriteCache::new_sprite_material`].
    sprite_materials: Vec<Gd<ShaderMaterial>>,
    /// Data pass materials by [`DataKind`].
    data_materials: Vec<Gd<ShaderMaterial>>,
    color_viewport: Gd<SubViewport>,
    data_viewport: Gd<SubViewport>,
    /// Parent of the atlas pages and their shared world (page mode).
    pages: Gd<Node>,
    /// World of the pages: the first pass into a page clears it, the others
    /// keep what's there (clear modes of the viewport don't apply then).
    page_world: Gd<World3D>,
    page_clear_world: Gd<World3D>,
    /// Viewports of freed pages, see [`PAGE_POOL`].
    page_pool: Rc<RefCell<Vec<Gd<SubViewport>>>>,
    /// Page passes render into until it's full (page mode).
    open_page: Option<PageRef>,
    /// Sprites waiting to be moved, and moved in the pass being drawn.
    moves: Vec<Move>,
    moving: Vec<Move>,
    /// Canvas nodes copying the moved sprites in the pass being drawn.
    copies: Vec<Gd<Sprite2D>>,
    /// Copies texels as they are (premultiplied blend over the empty page).
    copy_material: Gd<CanvasItemMaterial>,
    /// Number of pages alive.
    live_pages: Rc<Cell<i64>>,
    /// Pages the pass being drawn renders into (page mode) and where their
    /// data images are relative to the color ones.
    pass_pages: Vec<PageRef>,
    data_offset: Vector2i,
    /// Size of the last pass's atlas or page.
    last_atlas: Vector2i,
    /// Instances of the atlas pass being drawn.
    instances: Vec<Gd<MeshInstance3D>>,
    /// Sprites waiting for the next atlas pass.
    queue: Vec<Job>,
    /// Frustum planes of the scene's camera (empty: everything is in view).
    view: Vec<Plane>,
    /// Sprites of the atlas pass being drawn this frame.
    rendering: Vec<Job>,
    /// Whether the next atlas pass is already scheduled.
    scheduled: bool,
    /// Seconds until expired sprites are freed next time.
    until_cleanup: f64,
    /// Whether sprites can be copied on the GPU (otherwise atlas pages are
    /// used).
    gpu_available: bool,
    /// Whether the pass being drawn is copied on the GPU.
    gpu_copy: bool,
    downloads: Rc<RefCell<Vec<Download>>>,
    /// Expired sprites kept in RAM.
    ram: RamCache,
    /// Shared by all sprites.
    pub quad_mesh: Gd<QuadMesh>,
    this: Weak<RefCell<SpriteCache>>,
    post_draw: Option<Callable>,
    stats: Stats,
}

/// Work done by the cache, see [`SpriteCache::stats`].
#[derive(Default)]
struct Stats {
    /// Atlas passes and sprites rendered in them.
    passes: u64,
    sprites: u64,
    /// Microseconds spent laying out and setting up passes, reading or
    /// copying the atlas, creating materials and posing skinned meshes.
    setup_usec: u64,
    read_usec: u64,
    finish_usec: u64,
    skin_usec: u64,
    /// Size of the atlas in the last pass.
    atlas: Vector2i,
    /// Frames processed by the renderer and microseconds it spent in them.
    frames: u64,
    process_usec: u64,
    /// Atlas pages created, reused from the pool and read back (page mode).
    pages: u64,
    pages_reused: u64,
    reads: u64,
    /// Sprites moved out of mostly empty pages.
    moved: u64,
    /// Sprites put into RAM, restored from it, dropped from it, and
    /// microseconds spent storing (reading pages back) and restoring.
    stored: u64,
    restored: u64,
    ram_dropped: u64,
    store_usec: u64,
    restore_usec: u64,
}

impl SpriteCache {
    /// Cache rendering with given settings, its viewports must be added to
    /// the tree (see [`SpriteCache::viewports`]).
    pub fn create(settings: Settings) -> CacheRef {
        let mut environment = Environment::new_gd();
        environment.set_ambient_source(AmbientSource::COLOR);
        environment.set_ambient_light_color(Color::WHITE);
        environment.set_ambient_light_energy(1.);
        environment.set_reflection_source(ReflectionSource::DISABLED);
        environment.set_tonemapper(ToneMapper::LINEAR);
        let data_shader = load::<Shader>(DATA_SHADER_PATH);
        let data_materials = [DataKind::Lit, DataKind::Unshaded, DataKind::Skip]
            .iter()
            .map(|kind| {
                let mut material = ShaderMaterial::new_gd();
                material.set_shader(&data_shader);
                material.set_shader_parameter("kind", &(*kind as i32).to_variant());
                material
            })
            .collect();
        let cache = Rc::new_cyclic(|this| {
            RefCell::new(Self {
                settings,
                style: Vec::new(),
                entries: HashMap::new(),
                shadow_meshes: HashMap::new(),
                skin_sources: HashMap::new(),
                posed_meshes: HashMap::new(),
                sprite_shader: load::<Shader>(SPRITE_SHADER_PATH),
                sprite_materials: Vec::new(),
                data_materials,
                color_viewport: create_viewport(Vector2i::new(ATLAS_WIDTH, ATLAS_STEP), World::Own(&environment)),
                data_viewport: create_viewport(Vector2i::new(ATLAS_WIDTH, ATLAS_STEP), World::Own(&environment)),
                pages: {
                    let mut pages = Node::new_alloc();
                    pages.set_name("Pages");
                    pages
                },
                page_world: {
                    // passes add to what's in a page
                    let mut keep = environment.duplicate_resource();
                    keep.set_background(BgMode::KEEP);
                    let mut world = World3D::new_gd();
                    world.set_environment(&keep);
                    world
                },
                page_clear_world: {
                    let mut world = World3D::new_gd();
                    world.set_environment(&environment);
                    world
                },
                open_page: None,
                moves: Vec::new(),
                moving: Vec::new(),
                copies: Vec::new(),
                copy_material: {
                    let mut material = CanvasItemMaterial::new_gd();
                    material.set_blend_mode(BlendMode::PREMULT_ALPHA);
                    material
                },
                live_pages: Rc::default(),
                pass_pages: Vec::new(),
                page_pool: Rc::default(),
                data_offset: Vector2i::ZERO,
                last_atlas: Vector2i::ZERO,
                instances: Vec::new(),
                queue: Vec::new(),
                view: Vec::new(),
                rendering: Vec::new(),
                scheduled: false,
                until_cleanup: 0.,
                gpu_available: renders_on_this_thread(),
                gpu_copy: false,
                downloads: Rc::default(),
                ram: RamCache::default(),
                quad_mesh: QuadMesh::new_gd(),
                this: this.clone(),
                post_draw: None,
                stats: Stats::default(),
            })
        });
        let weak = Rc::downgrade(&cache);
        let post_draw = Callable::from_fn("PixelSpriteCache.post_draw", move |_| {
            if let Some(cache) = weak.upgrade() {
                cache.borrow_mut().on_frame_post_draw();
            }
        });
        RenderingServer::singleton().connect("frame_post_draw", &post_draw);
        cache.borrow_mut().post_draw = Some(post_draw);
        cache
    }

    /// Atlas viewports and the parent of atlas pages, to be added to the
    /// tree.
    pub fn nodes(&self) -> [Gd<Node>; 3] {
        [
            self.color_viewport.clone().upcast(),
            self.data_viewport.clone().upcast(),
            self.pages.clone(),
        ]
    }

    /// Make sure the entry's images for picking are there: in page mode its
    /// page is read back (stalls the GPU) if it wasn't yet. Images of the GPU
    /// path arrive by themselves.
    pub fn ensure_images(&mut self, entry: &EntryRef) {
        let mut entry = entry.borrow_mut();
        if entry.has_images() {
            return;
        }
        let Some(page) = entry.page.clone() else {
            return;
        };
        let mut page = page.borrow_mut();
        if page.image.is_none() {
            let start = usec();
            page.image = page
                .viewport
                .get_texture()
                .and_then(|texture| texture.get_image())
                .map(|mut image| {
                    image.convert(Format::RGBA8);
                    image
                });
            self.stats.reads += 1;
            self.stats.read_usec += usec() - start;
        }
        let Some(image) = &page.image else {
            return;
        };
        let size = entry.size;
        let color = image.get_region(Rect2i::new(entry.color_origin, size));
        let data = image.get_region(Rect2i::new(entry.data_origin, size));
        entry.color_image = color.map(|region| region.get_data().to_vec());
        entry.data_image = data.map(|region| region.get_data().to_vec());
    }

    /// Number of cached sprites.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Count a frame the renderer processed in given time.
    pub fn add_process_time(&mut self, usec: u64) {
        self.stats.frames += 1;
        self.stats.process_usec += usec;
    }

    /// Counters of the work done so far, see
    /// `PixelSpriteRenderer.get_render_stats`.
    pub fn stats(&self) -> VarDictionary {
        let s = &self.stats;
        vdict! {
            "frames" => s.frames as i64,
            "process_ms" => s.process_usec as f64 / 1000.,
            "passes" => s.passes as i64,
            "sprites" => s.sprites as i64,
            "setup_ms" => s.setup_usec as f64 / 1000.,
            "read_ms" => s.read_usec as f64 / 1000.,
            "finish_ms" => s.finish_usec as f64 / 1000.,
            "skin_ms" => s.skin_usec as f64 / 1000.,
            "atlas" => s.atlas,
            "pages" => s.pages as i64,
            "pages_reused" => s.pages_reused as i64,
            "live_pages" => self.live_pages.get(),
            "moved" => s.moved as i64,
            "reads" => s.reads as i64,
            "gpu_copy" => self.gpu_available && !self.settings.atlas_pages,
            "stored" => s.stored as i64,
            "restored" => s.restored as i64,
            "ram_dropped" => s.ram_dropped as i64,
            "store_ms" => s.store_usec as f64 / 1000.,
            "restore_ms" => s.restore_usec as f64 / 1000.,
            "ram_sprites" => self.ram.sprites.len() as i64,
            "ram_mb" => self.ram.bytes as f64 / (1024. * 1024.),
        }
    }

    /// Sprite of given pose, rendered first if it isn't cached. Kept until
    /// released as many times.
    /// The sprite of `pose` for a body at `origin` (world): queued for
    /// rendering if it's new, before others when the body is in view.
    pub fn retain(&mut self, mut pose: Pose, origin: Vector3) -> EntryRef {
        let urgent = self.in_view(origin, pose_radius(&pose));
        let entry = match self.entries.get(&pose.key) {
            Some(entry) => {
                if urgent && let Some(job) = self.queue.iter_mut().find(|job| Rc::ptr_eq(&job.entry, entry)) {
                    job.urgent = true;
                }
                entry.clone()
            }
            None if self.ram.sprites.contains_key(&pose.key) => self.restore(&pose.key),
            None => {
                self.pose_skins(&mut pose);
                let entry = Rc::new(RefCell::new(Entry {
                    shadow_mesh: self.shadow_mesh(&pose),
                    ..Default::default()
                }));
                self.entries.insert(pose.key.clone(), entry.clone());
                self.queue.push(Job {
                    entry: entry.clone(),
                    pose,
                    size: Vector2i::ZERO,
                    slot: Vector2i::ZERO,
                    page: 0,
                    urgent,
                });
                self.schedule();
                entry
            }
        };
        entry.borrow_mut().users += 1;
        entry
    }

    /// Frustum planes of the scene's camera, for [`SpriteCache::retain`].
    pub fn set_view(&mut self, planes: Vec<Plane>) {
        self.view = planes;
    }

    /// Sprites requested by bodies in view that aren't rendered yet.
    pub fn pending_in_view(&self) -> usize {
        self.queue
            .iter()
            .chain(&self.rendering)
            .filter(|job| job.urgent)
            .count()
            + self.moves.iter().chain(&self.moving).filter(|m| m.restore).count()
    }

    fn in_view(&self, origin: Vector3, radius: f32) -> bool {
        self.view.iter().all(|plane| plane.distance_to(origin) <= radius)
    }

    /// Use an entry a sprite found by [`Entry::moved_to`].
    pub fn retain_entry(&mut self, entry: &EntryRef) {
        entry.borrow_mut().users += 1;
    }

    pub fn release(&mut self, entry: &EntryRef) {
        let mut entry = entry.borrow_mut();
        entry.users -= 1;
        if entry.users == 0 {
            entry.unused_since = now();
        }
    }

    /// Change shader parameters of all sprites, also those already rendered.
    pub fn set_style(&mut self, style: Vec<(StringName, Variant)>) {
        self.style = style;
        for material in self.sprite_materials.clone() {
            self.apply_style(material);
        }
    }

    /// New material of a sprite (its own, see `PixelSprite`), kept up to date
    /// with the style until [`SpriteCache::drop_sprite_material`].
    pub fn new_sprite_material(&mut self) -> Gd<ShaderMaterial> {
        let mut material = ShaderMaterial::new_gd();
        material.set_shader(&self.sprite_shader);
        self.apply_style(material.clone());
        self.sprite_materials.push(material.clone());
        material
    }

    pub fn drop_sprite_material(&mut self, material: &Gd<ShaderMaterial>) {
        let id = material.instance_id();
        self.sprite_materials.retain(|m| m.instance_id() != id);
    }

    /// Change one style parameter of all sprites (and new ones).
    pub fn set_style_value(&mut self, param: StringName, value: Variant) {
        match self.style.iter_mut().find(|(name, _)| *name == param) {
            Some(entry) => entry.1 = value.clone(),
            None => self.style.push((param.clone(), value.clone())),
        }
        for material in &mut self.sprite_materials {
            material.set_shader_parameter(&param, &value);
        }
    }

    /// Free expired sprites, store downloaded images.
    pub fn process(&mut self, delta: f64) {
        let downloads = std::mem::take(&mut *self.downloads.borrow_mut());
        for (entry, is_data, data) in downloads {
            if let Some(entry) = entry.upgrade() {
                let mut entry = entry.borrow_mut();
                if is_data {
                    entry.data_image = Some(data);
                } else {
                    entry.color_image = Some(data);
                }
            }
        }
        self.until_cleanup -= delta;
        if self.until_cleanup > 0. {
            return;
        }
        self.until_cleanup = CLEANUP_INTERVAL;
        let now = now();
        let keep_time = self.settings.keep_time;
        let open = self.open_page.clone();
        let expired: Vec<PoseKey> = self
            .entries
            .iter()
            .filter(|(_, entry_ref)| {
                let entry = entry_ref.borrow();
                // held by the map only: not shown, moved from or drawn; not
                // in the open page (kept anyway, nothing would be freed)
                entry.users <= 0
                    && Rc::strong_count(entry_ref) == 1
                    && entry.is_ready
                    && now - entry.unused_since > keep_time
                    && !(open.is_some()
                        && entry
                            .page
                            .as_ref()
                            .zip(open.as_ref())
                            .is_some_and(|(a, b)| Rc::ptr_eq(a, b)))
            })
            .map(|(key, _)| key.clone())
            .collect();
        for key in expired {
            if let Some(entry) = self.entries.get(&key).cloned() {
                self.store(&key, &entry);
                self.entries.remove(&key);
                self.free_textures(&mut entry.borrow_mut());
            }
        }
        self.stats.ram_dropped += self
            .ram
            .trim(now - self.settings.ram_keep_time, self.settings.ram_bytes);
        self.move_from_empty_pages();
        // referenced only here
        self.shadow_meshes
            .retain(|_, mesh| mesh.as_ref().is_some_and(|mesh| mesh.get_reference_count() > 1));
        self.posed_meshes.retain(|_, mesh| mesh.get_reference_count() > 1);
        self.skin_sources
            .retain(|id, _| Gd::<Mesh>::try_from_instance_id(*id).is_ok());
    }

    /// Free everything on the GPU and stop rendering.
    pub fn shutdown(&mut self) {
        if let Some(post_draw) = self.post_draw.take() {
            RenderingServer::singleton().disconnect("frame_post_draw", &post_draw);
        }
        let entries: Vec<EntryRef> = self.entries.drain().map(|(_, entry)| entry).collect();
        for entry in entries {
            self.free_textures(&mut entry.borrow_mut());
        }
        self.ram.clear();
        self.queue.clear();
        self.rendering.clear();
        self.open_page = None;
        self.pass_pages.clear();
        self.moves.clear();
        self.moving.clear();
        self.clear_instances();
    }

    /// Keep an expiring entry's images in RAM (unless RAM is off). In page
    /// mode its page is read back if the images aren't there (once: the
    /// images of all its sprites are taken).
    fn store(&mut self, key: &PoseKey, entry_ref: &EntryRef) {
        if self.settings.ram_bytes == 0 || self.settings.ram_keep_time <= 0. {
            return;
        }
        let start = usec();
        if !entry_ref.borrow().has_images() {
            self.read_page_images(entry_ref);
        }
        let mut entry = entry_ref.borrow_mut();
        let (Some(color), Some(data)) = (entry.color_image.take(), entry.data_image.take()) else {
            return;
        };
        let format = match rendering_device() {
            Some(mut rd) if entry.color_rd.is_valid() => rd
                .texture_get_format(entry.color_rd)
                .map_or(DataFormat::R8G8B8A8_UNORM, |format| format.get_format()),
            _ => DataFormat::R8G8B8A8_UNORM,
        };
        let stored = Stored {
            rect: entry.rect,
            depth_range: entry.depth_range,
            pixels_per_unit: entry.pixels_per_unit,
            size: entry.size,
            color,
            data,
            shadow_mesh: entry.shadow_mesh.clone(),
            format,
            order: (0, 0),
            bytes: 0,
        };
        self.ram.insert(key.clone(), stored, entry.unused_since);
        self.stats.stored += 1;
        self.stats.store_usec += usec() - start;
    }

    /// Read the entry's page back (page mode) and give its sprites lacking
    /// them their images.
    fn read_page_images(&mut self, entry: &EntryRef) {
        let Some(page) = entry.borrow().page.clone() else {
            return;
        };
        let cached = page.borrow().image.clone();
        let image = cached.or_else(|| {
            self.stats.reads += 1;
            page.borrow()
                .viewport
                .get_texture()
                .and_then(|texture| texture.get_image())
                .map(|mut image| {
                    image.convert(Format::RGBA8);
                    image
                })
        });
        let Some(image) = image else {
            return;
        };
        for entry_ref in self.entries.values() {
            let Ok(mut entry) = entry_ref.try_borrow_mut() else {
                continue;
            };
            if !entry.is_ready || entry.has_images() || !entry.page.as_ref().is_some_and(|p| Rc::ptr_eq(p, &page)) {
                continue;
            }
            let size = entry.size;
            let color = image.get_region(Rect2i::new(entry.color_origin, size));
            let data = image.get_region(Rect2i::new(entry.data_origin, size));
            entry.color_image = color.map(|region| region.get_data().to_vec());
            entry.data_image = data.map(|region| region.get_data().to_vec());
        }
    }

    /// New entry of a sprite kept in RAM: on the GPU path ready at once,
    /// in page mode once it's copied into the open page in the next pass.
    fn restore(&mut self, key: &PoseKey) -> EntryRef {
        let start = usec();
        let stored = self.ram.remove(key).expect("stored sprite");
        let gpu = self.gpu_available && !self.settings.atlas_pages;
        let mut entry = Entry {
            rect: stored.rect,
            depth_range: stored.depth_range,
            pixels_per_unit: stored.pixels_per_unit,
            size: stored.size,
            shadow_mesh: stored.shadow_mesh,
            ..Default::default()
        };
        let mut from = None;
        if gpu && let Some(mut rd) = rendering_device() {
            entry.color_rd = upload_sprite(&mut rd, stored.format, stored.size, &stored.color);
            entry.data_rd = upload_sprite(&mut rd, stored.format, stored.size, &stored.data);
            entry.textures = [entry.color_rd, entry.data_rd]
                .into_iter()
                .map(|rid| {
                    let mut texture = Texture2Drd::new_gd();
                    texture.set_texture_rd_rid(rid);
                    texture.upcast()
                })
                .collect();
            entry.is_ready = true;
        } else {
            // colors above the data, copied into a page in the next pass
            let mut pixels = stored.color.clone();
            pixels.extend_from_slice(&stored.data);
            let image = Image::create_from_data(
                stored.size.x,
                stored.size.y * 2,
                false,
                Format::RGBA8,
                &PackedByteArray::from(pixels),
            );
            from = image.as_ref().and_then(ImageTexture::create_from_image);
        }
        entry.color_image = Some(stored.color);
        entry.data_image = Some(stored.data);
        let entry = Rc::new(RefCell::new(entry));
        self.entries.insert(key.clone(), entry.clone());
        if let Some(from) = from {
            self.moves.push(Move {
                key: key.clone(),
                entry: entry.clone(),
                from: from.upcast(),
                color_origin: Vector2i::ZERO,
                data_origin: Vector2i::new(0, stored.size.y),
                size: stored.size,
                slot: Vector2i::ZERO,
                page: 0,
                restore: true,
            });
            self.schedule();
        }
        self.stats.restored += 1;
        self.stats.restore_usec += usec() - start;
        entry
    }

    /// Replace the skinned meshes (and meshes with blend shape weights) of the
    /// pose by static meshes of their poses (cached by the shadow key: the
    /// same pose for any camera).
    fn pose_skins(&mut self, pose: &mut Pose) {
        let start = usec();
        for (i, part) in pose.parts.iter_mut().enumerate() {
            if !part.needs_posing() {
                continue;
            }
            let key = (pose.key.shadow.clone(), i);
            let posed = match self.posed_meshes.get(&key) {
                Some(mesh) => mesh.clone(),
                None => {
                    let source = self
                        .skin_sources
                        .entry(part.mesh.instance_id())
                        .or_insert_with(|| Rc::new(SkinSource::read(&part.mesh)))
                        .clone();
                    let mesh = source.pose(part.binds.as_deref(), &part.blend_weights);
                    self.posed_meshes.insert(key, mesh.clone());
                    mesh
                }
            };
            part.mesh = posed.upcast();
        }
        self.stats.skin_usec += usec() - start;
    }

    /// Shadow mesh of the pose, merged from its meshes casting shadows (one
    /// surface per material) if it isn't cached. None without such meshes.
    fn shadow_mesh(&mut self, pose: &Pose) -> Option<Gd<ArrayMesh>> {
        if let Some(mesh) = self.shadow_meshes.get(&pose.key.shadow) {
            return mesh.clone();
        }
        let mut tools: Vec<(Option<Gd<Material>>, Gd<SurfaceTool>)> = Vec::new();
        for part in pose.parts.iter().filter(|part| part.casts_shadow) {
            if part.mesh.clone().try_cast::<PointMesh>().is_ok() {
                continue;
            }
            let array_mesh = part.mesh.clone().try_cast::<ArrayMesh>().ok();
            for i in 0..part.mesh.get_surface_count() {
                if array_mesh
                    .as_ref()
                    .is_some_and(|m| m.surface_get_primitive_type(i) != PrimitiveType::TRIANGLES)
                {
                    continue;
                }
                let material = part.material(i);
                let index = match tools.iter().position(|(m, _)| *m == material) {
                    Some(index) => index,
                    None => {
                        tools.push((material, SurfaceTool::new_gd()));
                        tools.len() - 1
                    }
                };
                tools[index].1.append_from(&part.mesh, i, part.transform);
            }
        }
        // surfaces without a material last
        tools.sort_by_key(|(material, _)| material.is_none());
        let mesh = (!tools.is_empty()).then(|| {
            let mut mesh = ArrayMesh::new_gd();
            for (material, mut tool) in tools {
                tool.commit_ex().existing(&mesh).done();
                if let Some(material) = material {
                    let surface = mesh.get_surface_count() - 1;
                    mesh.surface_set_material(surface, &material);
                }
            }
            mesh
        });
        self.shadow_meshes.insert(pose.key.shadow.clone(), mesh.clone());
        mesh
    }

    /// Render the queue in this frame (at the end of its processing).
    fn schedule(&mut self) {
        if self.scheduled {
            return;
        }
        self.scheduled = true;
        let weak = self.this.clone();
        Callable::from_fn("PixelSpriteCache.render_queue", move |_| {
            if let Some(cache) = weak.upgrade() {
                cache.borrow_mut().render_queue();
            }
        })
        .call_deferred(&[]);
    }

    /// Lay out the queued sprites in the atlas and set up its viewports to
    /// render them once.
    fn render_queue(&mut self) {
        let start = usec();
        self.render_queue_timed();
        self.stats.setup_usec += usec() - start;
    }

    fn render_queue_timed(&mut self) {
        self.scheduled = false;
        let start = usec();
        if !self.rendering.is_empty() || !self.moving.is_empty() || !self.pages.is_inside_tree() {
            // scheduled again once the atlas being drawn is read
            return;
        }
        let mut jobs = std::mem::take(&mut self.queue);
        // not those that expired meanwhile
        let entries = &self.entries;
        self.moves
            .retain(|m| entries.get(&m.key).is_some_and(|entry| Rc::ptr_eq(entry, &m.entry)));
        if jobs.is_empty() && self.moves.is_empty() {
            return;
        }
        self.gpu_copy = self.gpu_available && !self.settings.atlas_pages;
        let ppu = self.settings.pixels_per_unit;
        let mut widest = 0;
        for job in &mut jobs {
            measure(job, ppu);
            widest = widest.max(job.size.x);
        }
        // bodies in view first, then tall to short (packs best)
        jobs.sort_by_key(|job| (std::cmp::Reverse(job.urgent), std::cmp::Reverse(job.size.y)));
        // what this pass draws into: one atlas (GPU path, starts empty each
        // pass), or pages going on from where the last pass ended, more
        // pages while sprites are left (up to MAX_PAGES_PER_PASS)
        let mut targets: Vec<(Option<PageRef>, Shelves)> = Vec::new();
        if self.gpu_copy {
            targets.push((None, Shelves::new(ATLAS_WIDTH.max(widest), MAX_ATLAS_HEIGHT)));
        } else if let Some(page) = &self.open_page {
            let shelves = page.borrow().shelves;
            let fits = jobs
                .iter()
                .map(|job| job.size)
                .chain(self.moves.iter().map(|m| m.size))
                .any(|size| shelves.clone().place(size).is_some());
            // full: a new page
            if fits {
                targets.push((Some(page.clone()), shelves));
            }
        }
        let mut depth: f32 = 0.;
        for mut job in jobs {
            let Some((page, slot)) = self.place_in_pass(&mut targets, job.size, true) else {
                self.queue.push(job);
                continue;
            };
            job.page = page;
            job.slot = slot;
            depth = depth.max(job.entry.borrow().depth_range);
            self.rendering.push(job);
        }
        if !self.gpu_copy {
            for mut moved in std::mem::take(&mut self.moves) {
                // into the pass's pages, a new one only for moves alone
                let more = targets.is_empty() || moved.restore;
                match self.place_in_pass(&mut targets, moved.size, more) {
                    Some((page, slot)) => {
                        moved.page = page;
                        moved.slot = slot;
                        self.moving.push(moved);
                    }
                    None => self.moves.push(moved),
                }
            }
        }
        if self.rendering.is_empty() && self.moving.is_empty() {
            return;
        }
        // where the color and data images go: two atlas viewports or pages
        // with the data below the colors; pages share a world, so each is
        // drawn `span` further along x
        let mut viewports: Vec<(Gd<SubViewport>, Gd<SubViewport>)> = Vec::new();
        let mut pages: Vec<(PageRef, Shelves)> = Vec::new();
        let (size, data_offset) = if self.gpu_copy {
            let used = targets[0].1.used();
            let needed = Vector2::new(used.x as f32, used.y as f32);
            let size = ((needed / ATLAS_STEP as f32).ceil() * ATLAS_STEP as f32)
                .to_vector2i()
                .coord_max(self.color_viewport.get_size());
            viewports.push((self.color_viewport.clone(), self.data_viewport.clone()));
            (size, Vector2i::ZERO)
        } else {
            for (page, shelves) in targets {
                let page = page.expect("page");
                let viewport = page.borrow().viewport.clone();
                viewports.push((viewport.clone(), viewport));
                pages.push((page, shelves));
            }
            (
                Vector2i::new(PAGE_WIDTH, PAGE_HEIGHT * 2 + ATLAS_GAP),
                Vector2i::new(0, PAGE_HEIGHT + ATLAS_GAP),
            )
        };
        self.last_atlas = size;
        let span = (size.x as f32 / ppu + 1.) * 2.;
        // instances page by page; once the budget is spent the later pages
        // wait for the next pass (the first always renders)
        let mut rendering = std::mem::take(&mut self.rendering);
        rendering.sort_by_key(|job| job.page);
        let mut instances = Vec::new();
        let mut kept = viewports.len();
        let mut jobs = rendering.into_iter().peekable();
        for (page, (color_target, data_target)) in viewports.iter().enumerate() {
            if page > 0 && self.settings.pass_budget_usec > 0 && usec() - start > self.settings.pass_budget_usec {
                kept = page;
                break;
            }
            while let Some(job) = jobs.next_if(|job| job.page == page) {
                self.add_instances(&job, color_target, data_target, size, data_offset, span, &mut instances);
                self.rendering.push(job);
            }
        }
        for mut job in jobs {
            job.page = 0;
            self.queue.push(job);
        }
        for mut moved in std::mem::take(&mut self.moving) {
            if moved.page < kept {
                self.moving.push(moved);
            } else {
                moved.page = 0;
                self.moves.push(moved);
            }
        }
        viewports.truncate(kept);
        if !self.gpu_copy {
            // pages left out go back to the pool; the last kept one stays open
            pages.truncate(kept);
            self.pass_pages.clear();
            for (page, shelves) in pages {
                {
                    let mut page = page.borrow_mut();
                    page.shelves = shelves;
                    page.image = None;
                    let world = if page.fresh {
                        &self.page_clear_world
                    } else {
                        &self.page_world
                    };
                    if page.viewport.get_world_3d().as_ref() != Some(world) {
                        page.viewport.set_world_3d(world);
                    }
                    page.fresh = false;
                }
                self.pass_pages.push(page);
            }
            self.open_page = self.pass_pages.last().cloned();
        }
        for (i, (color, data)) in viewports.iter().enumerate() {
            let targets = if self.gpu_copy {
                vec![color.clone(), data.clone()]
            } else {
                vec![color.clone()]
            };
            for mut viewport in targets {
                if viewport.get_size() != size {
                    viewport.set_size(size);
                }
                if let Some(mut camera) = viewport.get_camera_3d() {
                    camera.set_size(size.y as f32 / ppu);
                    camera.set_position(Vector3::new(i as f32 * span, 0., depth + 1.));
                    camera.set_far((depth + 1.) * 2.);
                }
                viewport.set_update_mode(UpdateMode::ONCE);
            }
        }
        self.instances = instances;
        self.data_offset = data_offset;
        for moved in &self.moving {
            let mut color_target = viewports[moved.page].0.clone();
            for (from, to) in [
                (moved.color_origin, moved.slot),
                (moved.data_origin, moved.slot + data_offset),
            ] {
                let mut copy = Sprite2D::new_alloc();
                copy.set_texture(&moved.from);
                copy.set_centered(false);
                copy.set_region_enabled(true);
                copy.set_region_rect(Rect2::new(from.to_vector2(), moved.size.to_vector2()));
                copy.set_position(to.to_vector2());
                copy.set_texture_filter(TextureFilter::NEAREST);
                copy.set_material(&self.copy_material);
                color_target.add_child(&copy);
                self.copies.push(copy);
            }
        }
    }

    /// Instances drawing a job's body into its slot of a pass's target
    /// (colors and data), the page `span` along x by its index.
    #[allow(clippy::too_many_arguments)]
    fn add_instances(
        &self,
        job: &Job,
        color_target: &Gd<SubViewport>,
        data_target: &Gd<SubViewport>,
        size: Vector2i,
        data_offset: Vector2i,
        span: f32,
        instances: &mut Vec<Gd<MeshInstance3D>>,
    ) {
        let ppu = self.settings.pixels_per_unit;
        let (mut color_target, mut data_target) = (color_target.clone(), data_target.clone());
        let shift = Vector3::new(job.page as f32 * span, 0., 0.);
        // the sprite's rect onto its slot, the body turned as seen by the
        // pose's camera
        let entry = job.entry.borrow();
        let place = |slot: Vector2i| {
            let corner = Vector2::new(slot.x as f32 - size.x as f32 / 2., size.y as f32 / 2. - slot.y as f32) / ppu;
            let offset = corner - Vector2::new(entry.rect.position.x, entry.rect.end().y);
            Transform3D::new(
                job.pose.camera_basis.inverse(),
                shift + Vector3::new(offset.x, offset.y, 0.),
            )
        };
        // the sprite's data materials (depth_range per sprite, freed
        // with the pass's instances)
        let mut job_data: [Option<Gd<ShaderMaterial>>; 3] = Default::default();
        for part in &job.pose.parts {
            let mut color = create_instance(part, place(job.slot));
            if let Some(material) = &part.material_override {
                color.set_material_override(material);
            }
            for (i, material) in part.surface_materials.iter().enumerate() {
                if let Some(material) = material {
                    color.set_surface_override_material(i as i32, material);
                }
            }
            color_target.add_child(&color);
            let mut data = create_instance(part, place(job.slot + data_offset));
            for i in 0..part.mesh.get_surface_count() {
                let kind = part.data_kind(i) as usize;
                let material = job_data[kind].get_or_insert_with(|| {
                    let mut material = self.data_materials[kind].duplicate_resource();
                    material.set_shader_parameter("depth_range", &entry.depth_range.to_variant());
                    material
                });
                data.set_surface_override_material(i, &*material);
            }
            data_target.add_child(&data);
            instances.push(color);
            instances.push(data);
        }
    }

    /// First fit of a sprite of `size` into the pass's targets: index and
    /// slot. With `more` (page mode) a new page is opened when it fits
    /// nowhere and the pass has room for one.
    fn place_in_pass(
        &mut self,
        targets: &mut Vec<(Option<PageRef>, Shelves)>,
        size: Vector2i,
        more: bool,
    ) -> Option<(usize, Vector2i)> {
        for (i, (_, shelves)) in targets.iter_mut().enumerate() {
            if let Some(slot) = shelves.place(size) {
                return Some((i, slot));
            }
        }
        if self.gpu_copy || !more || targets.len() >= MAX_PAGES_PER_PASS {
            return None;
        }
        let page = self.new_page();
        let mut shelves = page.borrow().shelves;
        self.open_page = Some(page.clone());
        let slot = shelves.place(size)?;
        targets.push((Some(page), shelves));
        Some((targets.len() - 1, slot))
    }

    fn on_frame_post_draw(&mut self) {
        if self.rendering.is_empty() && self.moving.is_empty() {
            return;
        }
        if !self.moving.is_empty() {
            self.finish_moves();
        }
        let jobs = std::mem::take(&mut self.rendering);
        let start = usec();
        if self.gpu_copy {
            self.copy_sprites(&jobs);
        } else {
            self.use_page(&jobs);
        }
        let read = usec();
        for job in &jobs {
            self.finish_sprite(job);
        }
        self.stats.passes += 1;
        self.stats.sprites += jobs.len() as u64;
        self.stats.read_usec += read - start;
        self.stats.finish_usec += usec() - read;
        self.stats.atlas = self.last_atlas;
        self.clear_instances();
        if !self.queue.is_empty() || !self.moves.is_empty() {
            self.schedule();
        }
    }

    /// Copy the sprites of an atlas pass on the GPU into their own textures
    /// and request their images for picking.
    fn copy_sprites(&mut self, jobs: &[Job]) {
        let server = RenderingServer::singleton();
        let Some(mut rd) = rendering_device() else {
            return;
        };
        let color_source = server.texture_get_rd_texture(self.color_viewport.get_texture().unwrap().get_rid());
        let data_source = server.texture_get_rd_texture(self.data_viewport.get_texture().unwrap().get_rid());
        let rgba8 = is_rgba8(&rd, color_source) && is_rgba8(&rd, data_source);
        if !rgba8 {
            godot_error!("Atlas isn't RGBA8, pixel sprites can't be picked");
        }
        for job in jobs {
            let color_rd = copy_sprite(&mut rd, color_source, job);
            let data_rd = copy_sprite(&mut rd, data_source, job);
            let mut entry = job.entry.borrow_mut();
            entry.size = job.size;
            entry.color_rd = color_rd;
            entry.data_rd = data_rd;
            let mut textures = Vec::new();
            for rid in [color_rd, data_rd] {
                let mut texture = Texture2Drd::new_gd();
                texture.set_texture_rd_rid(rid);
                textures.push(texture.upcast());
            }
            entry.textures = textures;
            drop(entry);
            if rgba8 {
                for (rid, is_data) in [(color_rd, false), (data_rd, true)] {
                    let downloads = self.downloads.clone();
                    let weak = Rc::downgrade(&job.entry);
                    let callback = Callable::from_fn("PixelSpriteCache.downloaded", move |args| {
                        if let Some(data) = args.first().and_then(|a| a.try_to::<PackedByteArray>().ok()) {
                            downloads.borrow_mut().push((weak.clone(), is_data, data.to_vec()));
                        }
                    });
                    rd.texture_get_data_async(rid, 0, &callback);
                }
            }
        }
    }

    /// A new empty atlas page, its viewport from the pool if there's one.
    fn new_page(&mut self) -> PageRef {
        let size = Vector2i::new(PAGE_WIDTH, PAGE_HEIGHT * 2 + ATLAS_GAP);
        let pooled = {
            let mut pool = self.page_pool.borrow_mut();
            pool.retain(|viewport| viewport.is_instance_valid());
            pool.pop()
        };
        let viewport = match pooled {
            Some(viewport) => {
                self.stats.pages_reused += 1;
                viewport
            }
            None => {
                let viewport = create_viewport(size, World::Shared(&self.page_world));
                self.pages.add_child(&viewport);
                self.stats.pages += 1;
                viewport
            }
        };
        self.live_pages.set(self.live_pages.get() + 1);
        Rc::new(RefCell::new(Page {
            viewport,
            pool: self.page_pool.clone(),
            alive: self.live_pages.clone(),
            shelves: Shelves::new(PAGE_WIDTH, PAGE_HEIGHT),
            fresh: true,
            image: None,
        }))
    }

    /// The moved sprites' entries are replaced by new ones in the page they
    /// were copied into. The old ones (and their page) stay untouched until
    /// the last sprite showing them has switched ([`Entry::moved_to`]).
    fn finish_moves(&mut self) {
        let moved = std::mem::take(&mut self.moving);
        for moved in moved {
            let Some(page) = self.pass_pages.get(moved.page).cloned() else {
                continue;
            };
            let Some(texture) = page.borrow().viewport.get_texture() else {
                continue;
            };
            let texture: Gd<Texture2D> = texture.upcast();
            let Some(current) = self.entries.get_mut(&moved.key) else {
                continue;
            };
            if !Rc::ptr_eq(current, &moved.entry) {
                continue;
            }
            if moved.restore {
                let mut entry = moved.entry.borrow_mut();
                entry.textures = vec![texture.clone(), texture];
                entry.page = Some(page);
                entry.color_origin = moved.slot;
                entry.data_origin = moved.slot + self.data_offset;
                entry.is_ready = true;
                continue;
            }
            let mut old = moved.entry.borrow_mut();
            let new = Rc::new(RefCell::new(Entry {
                is_ready: true,
                unused_since: now(),
                rect: old.rect,
                depth_range: old.depth_range,
                pixels_per_unit: old.pixels_per_unit,
                size: old.size,
                textures: vec![texture.clone(), texture],
                page: Some(page),
                color_origin: moved.slot,
                data_origin: moved.slot + self.data_offset,
                shadow_mesh: old.shadow_mesh.clone(),
                color_image: old.color_image.clone(),
                data_image: old.data_image.clone(),
                ..Default::default()
            }));
            old.moved_to = Some(new.clone());
            *current = new;
            self.stats.moved += 1;
        }
    }

    /// Queue the sprites of closed pages that are mostly empty for moving
    /// into the open page (page mode).
    fn move_from_empty_pages(&mut self) {
        if self.gpu_copy {
            return;
        }
        let open = self.open_page.clone();
        // live area and sprites per closed page
        let mut pages: Vec<(PageRef, i32, Vec<(PoseKey, EntryRef)>)> = Vec::new();
        for (key, entry_ref) in &self.entries {
            let entry = entry_ref.borrow();
            let Some(page) = &entry.page else {
                continue;
            };
            if !entry.is_ready || entry.moving || open.as_ref().is_some_and(|open| Rc::ptr_eq(open, page)) {
                continue;
            }
            let area = (entry.size.x + ATLAS_GAP) * (entry.size.y + ATLAS_GAP);
            match pages.iter_mut().find(|(p, _, _)| Rc::ptr_eq(p, page)) {
                Some((_, total, entries)) => {
                    *total += area;
                    entries.push((key.clone(), entry_ref.clone()));
                }
                None => pages.push((page.clone(), area, vec![(key.clone(), entry_ref.clone())])),
            }
        }
        let limit = (PAGE_WIDTH * PAGE_HEIGHT) as f32 * MOVE_BELOW;
        for (page, area, entries) in pages {
            if area as f32 >= limit {
                continue;
            }
            let Some(texture) = page.borrow().viewport.get_texture() else {
                continue;
            };
            for (key, entry_ref) in entries {
                let mut entry = entry_ref.borrow_mut();
                entry.moving = true;
                self.moves.push(Move {
                    key,
                    entry: entry_ref.clone(),
                    from: texture.clone().upcast(),
                    color_origin: entry.color_origin,
                    data_origin: entry.data_origin,
                    size: entry.size,
                    slot: Vector2i::ZERO,
                    page: 0,
                    restore: false,
                });
            }
        }
        if !self.moves.is_empty() {
            self.schedule();
        }
    }

    /// Let the sprites of a pass use the page they were rendered into.
    fn use_page(&mut self, jobs: &[Job]) {
        let pages = std::mem::take(&mut self.pass_pages);
        for job in jobs {
            let Some(page) = pages.get(job.page) else {
                continue;
            };
            let Some(texture) = page.borrow().viewport.get_texture() else {
                continue;
            };
            let texture: Gd<Texture2D> = texture.upcast();
            let mut entry = job.entry.borrow_mut();
            entry.size = job.size;
            entry.color_origin = job.slot;
            entry.data_origin = job.slot + self.data_offset;
            entry.page = Some(page.clone());
            entry.textures = vec![texture.clone(), texture.clone()];
        }
    }

    /// The sprite's images are there, it's shown from now on.
    fn finish_sprite(&mut self, job: &Job) {
        let mut entry = job.entry.borrow_mut();
        if entry.textures.len() == 2 {
            entry.is_ready = true;
        }
    }

    /// Free the sprite's GPU textures, its images stay for picking.
    fn free_textures(&mut self, entry: &mut Entry) {
        for texture in entry.textures.drain(..) {
            if let Ok(mut texture) = texture.try_cast::<Texture2Drd>() {
                texture.set_texture_rd_rid(Rid::Invalid);
            }
        }
        if let Some(mut rd) = rendering_device() {
            for rid in [entry.color_rd, entry.data_rd] {
                if rid.is_valid() {
                    rd.free_rid(rid);
                }
            }
        }
        entry.color_rd = Rid::Invalid;
        entry.data_rd = Rid::Invalid;
        entry.page = None;
    }

    fn apply_style(&self, mut material: Gd<ShaderMaterial>) {
        for (param, value) in &self.style {
            material.set_shader_parameter(param, value);
        }
    }

    fn clear_instances(&mut self) {
        for mut copy in self.copies.drain(..) {
            if copy.is_instance_valid() {
                copy.queue_free();
            }
        }
        for mut instance in self.instances.drain(..) {
            if instance.is_instance_valid() {
                if let Some(mut parent) = instance.get_parent() {
                    parent.remove_child(&instance);
                }
                instance.queue_free();
            }
        }
    }
}

/// Radius of a sphere around the body's origin containing its meshes.
fn pose_radius(pose: &Pose) -> f32 {
    let mut radius: f32 = 0.;
    for part in &pose.parts {
        let aabb = part.transform * part.mesh.get_aabb();
        for corner in aabb.corners() {
            radius = radius.max(corner.length());
        }
    }
    radius
}

/// Compute the job's sprite size and its entry's rect and depth range.
fn measure(job: &mut Job, ppu: f32) {
    let to_view = job.pose.camera_basis.transposed();
    let mut low = Vector3::splat(f32::INFINITY);
    let mut high = Vector3::splat(f32::NEG_INFINITY);
    for part in &job.pose.parts {
        let aabb = part.transform * part.mesh.get_aabb();
        for corner in aabb.corners() {
            let corner = to_view * corner;
            low = low.coord_min(corner);
            high = high.coord_max(corner);
        }
    }
    if job.pose.parts.is_empty() {
        low = Vector3::ZERO;
        high = Vector3::ZERO;
    }
    // the body's origin is on a pixel corner, so the sprite doesn't jitter
    // between poses
    let px_low = Vector2i::new((low.x * ppu).floor() as i32, (low.y * ppu).floor() as i32) - Vector2i::ONE * MARGIN;
    let px_high = Vector2i::new((high.x * ppu).ceil() as i32, (high.y * ppu).ceil() as i32) + Vector2i::ONE * MARGIN;
    job.size = (px_high - px_low).coord_min(Vector2i::ONE * MAX_SIZE);
    let mut entry = job.entry.borrow_mut();
    entry.pixels_per_unit = ppu;
    entry.rect = Rect2::new(
        Vector2::new(px_low.x as f32, px_low.y as f32) / ppu,
        Vector2::new(job.size.x as f32, job.size.y as f32) / ppu,
    );
    entry.depth_range = low.z.abs().max(high.z.abs()) + 0.1;
}

/// New texture with the job's slot of the atlas texture.
fn copy_sprite(rd: &mut Gd<RenderingDevice>, source: Rid, job: &Job) -> Rid {
    let Some(source_format) = rd.texture_get_format(source) else {
        return Rid::Invalid;
    };
    let mut format = RdTextureFormat::new_gd();
    format.set_format(source_format.get_format());
    format.set_width(job.size.x as u32);
    format.set_height(job.size.y as u32);
    format.set_usage_bits(
        TextureUsageBits::SAMPLING_BIT | TextureUsageBits::CAN_COPY_TO_BIT | TextureUsageBits::CAN_COPY_FROM_BIT,
    );
    if is_rgba8(rd, source) {
        // sampled through an sRGB view as source_color
        format.add_shareable_format(DataFormat::R8G8B8A8_UNORM);
        format.add_shareable_format(DataFormat::R8G8B8A8_SRGB);
    }
    let texture = rd.texture_create(&format, &RdTextureView::new_gd());
    rd.texture_copy(
        source,
        texture,
        Vector3::new(job.slot.x as f32, job.slot.y as f32, 0.),
        Vector3::ZERO,
        Vector3::new(job.size.x as f32, job.size.y as f32, 1.),
        0,
        0,
        0,
        0,
    );
    texture
}

/// New sprite texture of given format holding the pixels (RGBA8).
fn upload_sprite(rd: &mut Gd<RenderingDevice>, data_format: DataFormat, size: Vector2i, pixels: &[u8]) -> Rid {
    let mut format = RdTextureFormat::new_gd();
    format.set_format(data_format);
    format.set_width(size.x as u32);
    format.set_height(size.y as u32);
    format.set_usage_bits(
        TextureUsageBits::SAMPLING_BIT | TextureUsageBits::CAN_COPY_TO_BIT | TextureUsageBits::CAN_COPY_FROM_BIT,
    );
    format.add_shareable_format(DataFormat::R8G8B8A8_UNORM);
    format.add_shareable_format(DataFormat::R8G8B8A8_SRGB);
    let mut data: Array<PackedByteArray> = Array::new();
    data.push(&PackedByteArray::from(pixels));
    rd.texture_create_ex(&format, &RdTextureView::new_gd())
        .data(&data)
        .done()
}

fn is_rgba8(rd: &Gd<RenderingDevice>, texture: Rid) -> bool {
    rd.clone().texture_get_format(texture).is_some_and(|format| {
        let format = format.get_format();
        format == DataFormat::R8G8B8A8_UNORM || format == DataFormat::R8G8B8A8_SRGB
    })
}

/// World of an atlas viewport.
enum World<'a> {
    /// New world with the environment.
    Own(&'a Gd<Environment>),
    Shared(&'a Gd<World3D>),
}

/// Atlas viewport with a camera looking along -Z, rendering only when a
/// pass is set up.
fn create_viewport(size: Vector2i, world: World) -> Gd<SubViewport> {
    let mut viewport = SubViewport::new_alloc();
    viewport.set_size(size);
    viewport.set_transparent_background(true);
    viewport.set_msaa_3d(Msaa::DISABLED);
    viewport.set_screen_space_aa(ScreenSpaceAa::DISABLED);
    viewport.set_use_debanding(false);
    viewport.set_disable_input(true);
    viewport.set_update_mode(UpdateMode::DISABLED);
    match world {
        World::Shared(world) => viewport.set_world_3d(world),
        World::Own(environment) => {
            let mut world = World3D::new_gd();
            world.set_environment(environment);
            viewport.set_world_3d(&world);
        }
    }
    let mut camera = Camera3D::new_alloc();
    camera.set_projection(ProjectionType::ORTHOGONAL);
    camera.set_keep_aspect_mode(KeepAspect::HEIGHT);
    camera.set_near(0.05);
    viewport.add_child(&camera);
    viewport
}

fn create_instance(part: &Part, place: Transform3D) -> Gd<MeshInstance3D> {
    let mut instance = MeshInstance3D::new_alloc();
    instance.set_mesh(&part.mesh);
    instance.set_transform(place * part.transform);
    instance.set_cast_shadows_setting(ShadowCastingSetting::OFF);
    instance
}

/// The rendering device, None under the Compatibility renderer and in
/// builds without one: Godot 4.8's web templates don't have the method
/// at all (calling it panics in gdext, "Failed to load class method").
fn rendering_device() -> Option<Gd<RenderingDevice>> {
    static HAS_METHOD: OnceLock<bool> = OnceLock::new();
    let has =
        *HAS_METHOD.get_or_init(|| ClassDb::singleton().class_has_method("RenderingServer", "get_rendering_device"));
    if has {
        RenderingServer::singleton().get_rendering_device()
    } else {
        None
    }
}

/// Whether the RenderingDevice exists and is used from this (the main)
/// thread: render thread calls then run right away. Otherwise sprites are
/// read back instead of copied on the GPU.
fn renders_on_this_thread() -> bool {
    let mut server = RenderingServer::singleton();
    if rendering_device().is_none() {
        return false;
    }
    let called = Arc::new(AtomicBool::new(false));
    server.call_on_render_thread(&Callable::from_custom(ThreadProbe(called.clone())));
    called.load(Ordering::SeqCst)
}

/// Callable only recording it was called, safe on any thread.
struct ThreadProbe(Arc<AtomicBool>);

impl PartialEq for ThreadProbe {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::hash::Hash for ThreadProbe {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        Arc::as_ptr(&self.0).hash(state);
    }
}

impl std::fmt::Display for ThreadProbe {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PixelSpriteCache.thread_probe")
    }
}

impl RustCallable for ThreadProbe {
    fn invoke(&mut self, _args: &[&Variant]) -> Variant {
        self.0.store(true, Ordering::SeqCst);
        Variant::nil()
    }
}

fn usec() -> u64 {
    Time::singleton().get_ticks_usec()
}

fn now() -> f64 {
    Time::singleton().get_ticks_msec() as f64 / 1000.
}
