//! [`PixelSprite`]: pixel art sprite drawing a body instead of its meshes.

use std::collections::HashMap;
use std::f32::consts::TAU;

use godot::builtin::math::ApproxEq;
use godot::classes::camera_3d::KeepAspect;
use godot::classes::geometry_instance_3d::ShadowCastingSetting;
use godot::classes::{
    CsgShape3D, Engine, GeometryInstance3D, INode3D, Material, Mesh, MeshInstance3D, Node3D, Script, ShaderMaterial,
};
use godot::prelude::*;

use crate::cache::{CacheRef, Entry, EntryRef, MAX_SPRITE_OUTLINE_WIDTH, Part, Pose};
use crate::skin;

/// Pixel art sprite drawing its parent's body instead of its meshes, added
/// by [PixelSpriteRenderer]: a camera facing quad through the parent's
/// origin showing the body rendered by the renderer. The meshes stay (they
/// may animate) but aren't drawn, the shadow is cast by the cached shadow
/// mesh of the shown sprite's pose, so it changes with the sprite.
///
/// The body is every [MeshInstance3D] and root [CSGShape3D] under the parent,
/// except under top level nodes and nodes of
/// [member PixelSpriteRenderer.excluded_classes]. Skinned meshes are drawn
/// in their skeleton's current pose.
///
/// The sprite is rendered again when the pose changes: on the parent's own
/// rotation at once, on camera rotation or animation of the body only when
/// [method update_sprite] is called (the renderer calls it periodically), so
/// animations are stepped like frames of pixel art and the old sprite turns
/// with the camera meanwhile. [method update_sprite] is cheap while nothing
/// the sprite depends on changed.
#[derive(GodotClass)]
#[class(init, tool, base=Node3D)]
pub struct PixelSprite {
    base: Base<Node3D>,

    /// The body drawn (the parent).
    target: Option<Gd<Node3D>>,

    cache: Option<CacheRef>,

    quad: Option<Gd<MeshInstance3D>>,

    /// The quad's own material: the shown pose's images (copied from its
    /// entry) and this sprite's highlight, tint, outline and see-through as
    /// material parameters. Not instance uniforms: the web export's shaders
    /// hold only 256 instance uniform values, 16 instances with them in the
    /// whole scene; the others read zeros.
    material: Option<Gd<ShaderMaterial>>,

    /// Casts the shadow of the shown sprite's pose.
    shadow: Option<Gd<MeshInstance3D>>,

    shown: Option<EntryRef>,

    /// Entry being rendered to be shown next.
    pending: Option<EntryRef>,

    /// Last shown entry having images for picking, used until the shown one
    /// gets them.
    picked: Option<EntryRef>,

    /// Meshes making up the body, scanned again once nodes were added or
    /// removed under the parent ([method invalidate_geometry]).
    geometry: Vec<BodyPart>,

    geometry_valid: bool,

    /// State the last pose was captured in, see [`PixelSprite::state`].
    state: Option<State>,

    /// Original render layers of the body's meshes (hidden by clearing them,
    /// they still animate) by their instance IDs (the meshes may be freed
    /// meanwhile).
    original_layers: HashMap<InstanceId, u32>,

    /// The parent's rotation in the last captured pose.
    pose_basis: Basis,

    /// Whether the pose couldn't be captured yet (meshes not built).
    #[init(val = true)]
    needs_update: bool,

    highlight: Color,

    // the default Color is opaque black
    #[init(val = Color::from_rgba(0., 0., 0., 0.))]
    flash: Color,

    /// Color blended over the sprite as a gradient: its alpha is the
    /// strength on the side [member tint_angle] points to, fading to none on
    /// the opposite side. Applied before the renderer's color settings
    /// (saturation, levels, palette). Transparent = no tint. Put a
    /// PixelSprite with it under a target in a scene, the renderer takes it
    /// over.
    #[export]
    #[var(set = set_tint_color)]
    #[init(val = Color::from_rgba(1., 1., 1., 0.))]
    tint_color: Color,

    /// Screen direction (degrees, 0 = right, 90 = up) of the tint's full
    /// strength side.
    #[export(range = (-180., 180., 1.))]
    #[var(set = set_tint_angle)]
    #[init(val = 90.)]
    tint_angle: f32,

    /// How the tint is blended: multiply, overlay, screen, soft light or
    /// color (the tint's hue and saturation with the body's luminosity: recolors
    /// keeping the shading).
    #[export(enum = (Multiply = 0, Overlay = 1, Screen = 2, SoftLight = 3, Color = 4))]
    #[var(set = set_tint_mode)]
    tint_mode: i32,

    /// Color of the sprite's own outline, drawn around the body's outline
    /// (the renderer's) in sprite pixels, e.g. white around a selected
    /// target. Transparent = none, alpha below 1 dithers it. Independent of
    /// the highlight (both show at once) and cheap to toggle: it's drawn by
    /// the quad, the sprite isn't rendered again.
    #[export]
    #[var(set = set_outline_color)]
    #[init(val = Color::from_rgba(1., 1., 1., 0.))]
    outline_color: Color,

    /// Width of the sprite's own outline in sprite pixels.
    #[export(range = (1., 2., 1.))]
    #[var(set = set_outline_width)]
    #[init(val = 1)]
    outline_width: i32,

    /// Whether the sprite fades out inside the renderer's see-through circle
    /// where it's in front of the circle's center (e.g. trees, walls; not
    /// the characters), see [member PixelSpriteRenderer.see_through_origin].
    #[export]
    #[var(set = set_see_through)]
    see_through: bool,
}

/// Mesh of the body with what checking it needs, found when the body is
/// scanned (fewer engine calls on every check).
#[derive(Clone)]
struct BodyPart {
    geometry: Gd<GeometryInstance3D>,
    /// Node3D parents up to the body (excluded), None if a node of another
    /// kind is in between.
    parents: Option<Vec<Gd<Node3D>>>,
    instance: Option<Gd<MeshInstance3D>>,
    csg: Option<Gd<CsgShape3D>>,
    skin: Option<std::rc::Rc<skin::SkinBinding>>,
}

/// What a sprite depends on: the camera's rotation relative to the body,
/// sprite settings and the shown meshes with their transforms relative to
/// the body, materials and meshes. Compared exactly.
type PartState = (
    InstanceId,
    Transform3D,
    Option<InstanceId>,
    Option<InstanceId>,
    Option<Vec<Transform3D>>,
    Vec<f32>,
);

#[derive(PartialEq)]
struct State {
    camera: Basis,
    pixels_per_unit: f32,
    view_angles: i32,
    /// Per mesh: instance, transform, material override, mesh, skin pose,
    /// blend shape weights.
    parts: Vec<PartState>,
}

#[godot_api]
impl PixelSprite {
    /// Emitted when the mouse starts or stops hovering the sprite's pixels
    /// (the nearest sprite under the mouse is hovered, see
    /// [member PixelSpriteRenderer.hover]).
    #[signal]
    pub fn hovered(hover: bool);

    /// The body drawn by the sprite (its parent), null outside the tree.
    #[func]
    pub fn get_target(&self) -> Option<Gd<Node3D>> {
        self.target.clone()
    }

    /// Capture the current pose and show its sprite (once rendered) if it
    /// differs from the shown one.
    #[func]
    pub fn update_sprite(&mut self) {
        let Some(cache) = self.cache.clone() else {
            return;
        };
        let Some(target) = self.target.clone() else {
            return;
        };
        let state = self.state();
        if !self.needs_update && state.is_some() && state == self.state {
            return;
        }
        let Some(pose) = self.capture_pose() else {
            self.needs_update = true;
            return;
        };
        self.needs_update = false;
        self.state = state;
        self.pose_basis = target.get_global_basis();
        let mut cache = cache.borrow_mut();
        if let Some(pending) = self.pending.take() {
            cache.release(&pending);
        }
        let pending = cache.retain(pose, target.get_global_position());
        drop(cache);
        if self
            .shown
            .as_ref()
            .is_some_and(|shown| std::rc::Rc::ptr_eq(shown, &pending))
        {
            // back to the shown pose
            if let Some(cache) = &self.cache {
                cache.borrow_mut().release(&pending);
            }
            return;
        }
        self.pending = Some(pending);
        self.show_pending_if_ready();
    }

    /// Scan the body's meshes again and render the sprite again on the next
    /// update (nodes under the parent were added or removed, e.g. equipment).
    #[func]
    pub fn invalidate_geometry(&mut self) {
        self.geometry_valid = false;
        self.needs_update = true;
    }

    /// Highlight the body in given color, its alpha being the strength
    /// (light over the body, its silhouette and outline, see the renderer's
    /// highlight settings). Transparent color removes it.
    #[func]
    pub fn set_highlight(&mut self, color: Color) {
        self.highlight = color;
        self.set_parameter("highlight_color", color.to_variant());
    }

    #[func]
    pub fn get_highlight(&self) -> Color {
        self.highlight
    }

    /// Blend a flat color over the whole sprite, body and outline (not the
    /// sprite's own outline, [member outline_color]), its alpha being the
    /// opacity, e.g. while the body is hurt. Unlit, independent of the
    /// highlight. Transparent color removes it.
    #[func]
    pub fn set_flash(&mut self, color: Color) {
        self.flash = color;
        self.set_parameter("flash_color", color.to_variant());
    }

    #[func]
    pub fn get_flash(&self) -> Color {
        self.flash
    }

    #[func]
    pub fn set_tint_color(&mut self, color: Color) {
        self.tint_color = color;
        self.apply_tint();
    }

    #[func]
    pub fn set_tint_angle(&mut self, degrees: f32) {
        self.tint_angle = degrees;
        self.apply_tint();
    }

    #[func]
    pub fn set_tint_mode(&mut self, mode: i32) {
        self.tint_mode = mode;
        self.apply_tint();
    }

    #[func]
    pub fn set_outline_color(&mut self, color: Color) {
        self.outline_color = color;
        self.set_parameter("sprite_outline_color", color.to_variant());
    }

    #[func]
    pub fn set_outline_width(&mut self, width: i32) {
        self.outline_width = width.clamp(1, MAX_SPRITE_OUTLINE_WIDTH);
        self.set_parameter("sprite_outline_width", self.outline_width.to_variant());
    }

    #[func]
    pub fn set_see_through(&mut self, see_through: bool) {
        self.see_through = see_through;
        self.set_parameter("see_through", see_through.to_variant());
    }

    /// Distance along the ray (of the viewport's camera) to the pixel of the
    /// sprite it crosses, INF if it misses the sprite. Picks the body pixel
    /// perfect, outline included.
    #[func]
    pub fn intersect_ray(&mut self, origin: Vector3, direction: Vector3) -> f64 {
        self.intersect(origin, direction).map_or(f64::INFINITY, f64::from)
    }

    /// Whether the sprite shows the body's last captured pose: rendered,
    /// nothing waiting to be rendered.
    #[func]
    pub fn is_current(&self) -> bool {
        self.shown.is_some() && self.pending.is_none() && !self.needs_update
    }

    /// Rectangle of the shown sprite on its quad: position and size in world
    /// units relative to the body's origin (x right, y up on the screen),
    /// empty pixels around the body included. Empty while nothing shows.
    #[func]
    pub fn get_sprite_rect(&self) -> Rect2 {
        self.shown
            .as_ref()
            .map_or(Rect2::default(), |shown| shown.borrow().rect)
    }

    /// Pixels per world unit the shown sprite was rendered at, 0 while
    /// nothing shows.
    #[func]
    pub fn get_sprite_pixels_per_unit(&self) -> f32 {
        self.shown.as_ref().map_or(0., |shown| shown.borrow().pixels_per_unit)
    }

    /// Whether the sprite may be seen: visible and within the frustum planes
    /// of the camera ([method Camera3D.get_frustum]). True until it shows a
    /// sprite.
    #[func]
    pub fn is_in_view(&self, frustum: Array<Plane>) -> bool {
        self.in_frustum(&frustum.iter_shared().collect::<Vec<_>>())
    }
}

#[godot_api]
impl INode3D for PixelSprite {
    fn enter_tree(&mut self) {
        if self.cache.is_none() && Engine::singleton().is_editor_hint() {
            // in an edited scene: only an icon's renderer draws in the editor
            return;
        }
        let target = self.base().get_parent().and_then(|p| p.try_cast::<Node3D>().ok());
        if target.is_none() {
            godot_error!("PixelSprite must be a child of a Node3D");
        }
        self.target = target;
        if self.quad.is_none() {
            self.create_children();
        }
    }

    fn exit_tree(&mut self) {
        if self.cache.is_none() && Engine::singleton().is_editor_hint() {
            return;
        }
        for (id, layers) in self.original_layers.drain() {
            if let Ok(mut geometry) = Gd::<GeometryInstance3D>::try_from_instance_id(id) {
                geometry.set_layer_mask(layers);
            }
        }
        if let Some(shadow) = &mut self.shadow {
            shadow.set_mesh(Gd::<Mesh>::null_arg());
        }
        self.geometry.clear();
        self.geometry_valid = false;
        self.state = None;
        if let Some(cache) = &self.cache {
            let mut cache = cache.borrow_mut();
            for entry in [self.pending.take(), self.shown.take()].into_iter().flatten() {
                cache.release(&entry);
            }
        }
        self.picked = None;
        if let Some(material) = self.material.take()
            && let Some(cache) = &self.cache
        {
            cache.borrow_mut().drop_sprite_material(&material);
        }
        if let Some(quad) = &mut self.quad {
            quad.set_visible(false);
            quad.set_material_override(Gd::<Material>::null_arg());
        }
        self.needs_update = true;
        self.target = None;
    }
}

impl PixelSprite {
    /// Show what was rendered meanwhile, follow the target's rotation: every
    /// frame by the renderer (not by the node's own `process`: the sprite
    /// of a paused or disabled body is kept up to date too).
    pub fn refresh(&mut self) {
        self.show_pending_if_ready();
        self.follow_moved();
        let Some(target) = self.target.as_ref().filter(|target| target.is_instance_valid()) else {
            return;
        };
        if self.needs_update || !target.get_global_basis().approx_eq(&self.pose_basis) {
            self.update_sprite();
        }
    }

    /// See [`PixelSprite::is_in_view`].
    pub fn in_frustum(&self, frustum: &[Plane]) -> bool {
        let Some(shown) = &self.shown else {
            return true;
        };
        if !self.base().is_visible_in_tree() {
            return false;
        }
        let radius = shown.borrow().radius();
        let position = self.base().get_global_position();
        frustum.iter().all(|plane| plane.distance_to(position) <= radius)
    }

    /// Sprite rendered by given cache.
    pub fn create(cache: CacheRef) -> Gd<Self> {
        let mut sprite = Self::new_alloc();
        sprite.set_name("PixelSprite");
        {
            let mut this = sprite.bind_mut();
            this.cache = Some(cache);
            this.create_children();
        }
        sprite
    }

    /// Take over a sprite that wasn't created by a renderer (put in a scene).
    pub fn adopt(&mut self, cache: CacheRef) {
        if self.cache.is_some() {
            return;
        }
        if let Some(quad) = &mut self.quad {
            quad.set_mesh(&cache.borrow().quad_mesh);
        }
        self.cache = Some(cache);
    }

    fn apply_tint(&mut self) {
        self.set_parameter("tint_color", self.tint_color.to_variant());
        self.set_parameter("tint_angle", self.tint_angle.to_radians().to_variant());
        self.set_parameter("tint_mode", self.tint_mode.to_variant());
    }

    /// Set a per-sprite parameter on the material (if there's one yet, else
    /// it's set when the material is created).
    fn set_parameter(&mut self, name: &str, value: Variant) {
        if let Some(material) = &mut self.material {
            material.set_shader_parameter(name, &value);
        }
    }

    /// The sprite's material, created by the cache (it applies the style).
    fn ensure_material(&mut self) -> Option<Gd<ShaderMaterial>> {
        if self.material.is_none() {
            let cache = self.cache.clone()?;
            self.material = Some(cache.borrow_mut().new_sprite_material());
            self.set_parameter("highlight_color", self.highlight.to_variant());
            self.set_parameter("flash_color", self.flash.to_variant());
            self.apply_tint();
            self.set_parameter("see_through", self.see_through.to_variant());
            self.set_parameter("sprite_outline_color", self.outline_color.to_variant());
            self.set_parameter("sprite_outline_width", self.outline_width.to_variant());
        }
        self.material.clone()
    }

    /// Switch to the copy of the shown entry if it was moved.
    fn follow_moved(&mut self) {
        while let Some(shown) = self.shown.clone() {
            let Some(new) = shown.borrow().moved_to.clone() else {
                return;
            };
            if let Some(cache) = &self.cache {
                let mut cache = cache.borrow_mut();
                cache.retain_entry(&new);
                cache.release(&shown);
            }
            if let Some(material) = &mut self.material {
                new.borrow().apply_to(material);
            }
            self.shown = Some(new);
        }
    }

    fn create_children(&mut self) {
        let mut quad = MeshInstance3D::new_alloc();
        if let Some(cache) = &self.cache {
            quad.set_mesh(&cache.borrow().quad_mesh);
        }
        quad.set_cast_shadows_setting(ShadowCastingSetting::OFF);
        quad.set_visible(false);
        let mut shadow = MeshInstance3D::new_alloc();
        shadow.set_cast_shadows_setting(ShadowCastingSetting::SHADOWS_ONLY);
        self.quad = Some(quad.clone());
        self.shadow = Some(shadow.clone());
        let mut base = self.base_mut();
        base.add_child(&quad);
        base.add_child(&shadow);
    }

    fn show_pending_if_ready(&mut self) {
        if !self.pending.as_ref().is_some_and(|pending| pending.borrow().is_ready) {
            return;
        }
        let Some(pending) = self.pending.take() else {
            return;
        };
        if let (Some(shown), Some(cache)) = (self.shown.take(), &self.cache) {
            cache.borrow_mut().release(&shown);
        }
        let material = self.ensure_material();
        {
            let entry = pending.borrow();
            if let Some(quad) = &mut self.quad {
                match material {
                    Some(mut material) => {
                        entry.apply_to(&mut material);
                        if quad.get_material_override().is_none() {
                            quad.set_material_override(&material);
                        }
                    }
                    None => quad.set_material_override(Gd::<Material>::null_arg()),
                }
                quad.set_custom_aabb(entry.aabb());
                quad.set_visible(true);
            }
            if let Some(shadow) = &mut self.shadow {
                match &entry.shadow_mesh {
                    Some(mesh) => shadow.set_mesh(mesh),
                    None => shadow.set_mesh(Gd::<Mesh>::null_arg()),
                }
            }
        }
        self.shown = Some(pending);
    }

    fn intersect(&mut self, origin: Vector3, _direction: Vector3) -> Option<f32> {
        let shown = self.shown.clone()?;
        if !self.base().is_visible_in_tree() {
            return None;
        }
        let cache = self.cache.clone()?;
        let settings = cache.borrow().settings.clone();
        let viewport = self.base().get_viewport()?;
        let camera = viewport.get_camera_3d()?;
        // the pixel under the ray decides, as the shader does at its center
        let render_size = viewport.get_texture()?.get_size();
        let to_render = render_size / viewport.get_visible_rect().size;
        let screen = ((camera.unproject_position(origin) * to_render).floor() + Vector2::new(0.5, 0.5)) / to_render;
        let origin = camera.project_ray_origin(screen);
        let direction = camera.project_ray_normal(screen);
        let view = camera.get_global_basis().orthonormalized();
        let (right, up, back) = (view.col_a(), view.col_b(), view.col_c());
        let facing = direction.dot(back);
        if facing.abs() < 1e-5 {
            return None;
        }
        let position = self.base().get_global_position();
        // distance to the entry's quad and the point on it the ray crosses
        let cross = |entry: &Entry| {
            let mut center = position;
            if settings.snap_to_pixels {
                // as the shader moves the quad
                let ppu = entry.pixels_per_unit;
                let plane = Vector2::new(center.dot(right), center.dot(up));
                let on_grid = (plane * ppu).round() / ppu;
                center += right * (on_grid.x - plane.x) + up * (on_grid.y - plane.y);
            }
            let distance = (center - origin).dot(back) / facing;
            let offset = origin + direction * distance - center;
            (distance, Vector2::new(offset.dot(right), offset.dot(up)))
        };
        // world units of an outline pixel
        let outline_step = |entry: &Entry| {
            if settings.outline_in_screen_pixels {
                // a screen pixel of the orthogonal camera
                let pixels = if camera.get_keep_aspect_mode() == KeepAspect::HEIGHT {
                    render_size.y
                } else {
                    render_size.x
                };
                camera.get_size() / pixels
            } else {
                1. / entry.pixels_per_unit
            }
        };
        if !shown.borrow().has_images() {
            // read back (page mode) only when the ray comes near the sprite
            let near = {
                let entry = shown.borrow();
                let reach = settings.outline_width as f32 * outline_step(&entry);
                entry.rect.grow(reach).contains_point(cross(&entry).1)
            };
            if near {
                cache.borrow_mut().ensure_images(&shown);
            }
        }
        if shown.borrow().has_images() {
            self.picked = Some(shown);
        }
        let picked = self.picked.clone()?;
        let picked = picked.borrow();
        let (distance, point) = cross(&picked);
        let depth = picked.depth_at(
            point,
            settings.outline_width,
            settings.outline_corners,
            outline_step(&picked),
        )?;
        Some(distance - depth / facing.abs())
    }

    /// The body as seen by the camera now, None if it can't be captured yet.
    fn capture_pose(&mut self) -> Option<Pose> {
        let target = self.target.clone()?;
        let camera = self.base().get_viewport()?.get_camera_3d()?;
        let settings = self.cache.as_ref()?.borrow().settings.clone();
        let mut camera_basis = (target.get_global_basis().inverse() * camera.get_global_basis()).orthonormalized();
        if settings.view_angles > 0 {
            // rotate the view around the body to the nearest of the directions
            let z = camera_basis.col_c();
            let yaw = z.x.atan2(z.z);
            let angle = TAU / settings.view_angles as f32;
            camera_basis = Basis::from_axis_angle(Vector3::UP, (yaw / angle).round() * angle - yaw) * camera_basis;
        }
        let mut parts = Vec::new();
        for part in self.geometry() {
            if !self.is_shown(&part) {
                continue;
            }
            let mut surface_materials = Vec::new();
            let mut binds = None;
            let mut blend_weights = Vec::new();
            let mesh = if let Some(csg) = &part.csg {
                let meshes = csg.get_meshes();
                if meshes.len() < 2 {
                    // built later in the frame
                    return None;
                }
                meshes.get(1).and_then(|m| m.try_to::<Gd<Mesh>>().ok())
            } else if let Some(instance) = &part.instance {
                let mesh = instance.get_mesh();
                if let Some(mesh) = &mesh {
                    for i in 0..mesh.get_surface_count() {
                        surface_materials.push(instance.get_surface_override_material(i));
                    }
                }
                binds = part.skin.as_ref().map(|skin| skin.bind_transforms(&skin.bone_poses()));
                blend_weights = blend_weights_of(instance);
                mesh
            } else {
                None
            };
            let Some(mesh) = mesh else {
                continue;
            };
            parts.push(Part {
                mesh,
                transform: self.relative_transform(&part),
                material_override: part.geometry.get_material_override(),
                surface_materials,
                casts_shadow: part.geometry.get_cast_shadows_setting() != ShadowCastingSetting::OFF,
                binds,
                blend_weights,
            });
        }
        let path = target.get_scene_file_path();
        let source = if path.is_empty() {
            target.instance_id().to_string()
        } else {
            path.to_string()
        };
        Some(Pose::new(source, settings.pixels_per_unit, camera_basis, parts))
    }

    /// What the sprite depends on now, None without a camera.
    fn state(&mut self) -> Option<State> {
        let target = self.target.clone()?;
        let camera = self.base().get_viewport()?.get_camera_3d()?;
        let (pixels_per_unit, view_angles) = {
            let cache = self.cache.as_ref()?.borrow();
            (cache.settings.pixels_per_unit, cache.settings.view_angles)
        };
        let mut parts = Vec::new();
        for part in self.geometry() {
            if self.is_shown(&part) {
                parts.push((
                    part.geometry.instance_id(),
                    self.relative_transform(&part),
                    part.geometry.get_material_override().map(|m| m.instance_id()),
                    part.instance
                        .as_ref()
                        .and_then(|instance| instance.get_mesh())
                        .map(|mesh| mesh.instance_id()),
                    part.skin.as_ref().map(|skin| skin.bone_poses()),
                    part.instance.as_ref().map(blend_weights_of).unwrap_or_default(),
                ));
            }
        }
        Some(State {
            camera: target.get_global_basis().inverse() * camera.get_global_basis(),
            pixels_per_unit,
            view_angles,
            parts,
        })
    }

    /// The body's drawn meshes, scanned again if invalidated. They're hidden
    /// from then on (the sprite and its shadow mesh draw them).
    fn geometry(&mut self) -> Vec<BodyPart> {
        if !self.geometry_valid {
            self.geometry_valid = true;
            self.geometry.clear();
            let excluded = self
                .cache
                .as_ref()
                .map(|cache| cache.borrow().settings.excluded_classes.clone())
                .unwrap_or_default();
            if let Some(target) = self.target.clone() {
                let mut found = Vec::new();
                find_geometry(&target.clone().upcast(), &excluded, &mut found);
                // meshes no longer part of the body are drawn again
                let ids: Vec<InstanceId> = found.iter().map(|geometry| geometry.instance_id()).collect();
                self.original_layers.retain(|id, layers| {
                    if ids.contains(id) {
                        return true;
                    }
                    if let Ok(mut geometry) = Gd::<GeometryInstance3D>::try_from_instance_id(*id) {
                        geometry.set_layer_mask(*layers);
                    }
                    false
                });
                for mut geometry in found {
                    let id = geometry.instance_id();
                    self.original_layers.entry(id).or_insert_with(|| {
                        let layers = geometry.get_layer_mask();
                        geometry.set_layer_mask(0);
                        layers
                    });
                    let instance = geometry.clone().try_cast::<MeshInstance3D>().ok();
                    self.geometry.push(BodyPart {
                        parents: parents_up_to(&geometry, &target),
                        csg: geometry.clone().try_cast::<CsgShape3D>().ok(),
                        skin: instance.as_ref().and_then(skin::SkinBinding::of).map(std::rc::Rc::new),
                        instance,
                        geometry,
                    });
                }
            }
        }
        self.geometry.retain(|part| part.geometry.is_instance_valid());
        self.geometry.clone()
    }

    /// Transform of a mesh of the body relative to the body. Composed of local
    /// transforms, so it stays exactly the same while the body moves.
    fn relative_transform(&self, part: &BodyPart) -> Transform3D {
        let geometry = &part.geometry;
        match (&part.parents, &self.target) {
            (Some(parents), _) => parents.iter().fold(geometry.get_transform(), |relative, parent| {
                parent.get_transform() * relative
            }),
            (None, Some(target)) => target.get_global_transform().affine_inverse() * geometry.get_global_transform(),
            (None, None) => geometry.get_transform(),
        }
    }

    /// Whether the mesh and all its parents up to the body are visible (the
    /// body itself may be hidden until it appears).
    fn is_shown(&self, part: &BodyPart) -> bool {
        if !part.geometry.is_visible() {
            return false;
        }
        match &part.parents {
            Some(parents) => parents.iter().all(|parent| parent.is_visible()),
            None => {
                let target = self.target.clone().map(|t| t.upcast::<Node>());
                let mut node = part.geometry.get_parent();
                while let Some(current) = node {
                    if Some(&current) == target.as_ref() {
                        break;
                    }
                    if let Ok(node_3d) = current.clone().try_cast::<Node3D>()
                        && !node_3d.is_visible()
                    {
                        return false;
                    }
                    node = current.get_parent();
                }
                true
            }
        }
    }
}

/// Blend shape weights of a mesh instance (empty without blend shapes).
fn blend_weights_of(instance: &Gd<MeshInstance3D>) -> Vec<f32> {
    (0..instance.get_blend_shape_count())
        .map(|i| instance.get_blend_shape_value(i))
        .collect()
}

/// Node3D parents of the geometry up to the target (excluded), None if a
/// node of another kind is in between.
fn parents_up_to(geometry: &Gd<GeometryInstance3D>, target: &Gd<Node3D>) -> Option<Vec<Gd<Node3D>>> {
    let target = target.clone().upcast::<Node>();
    let mut parents = Vec::new();
    let mut node = geometry.get_parent();
    while let Some(current) = node {
        if current == target {
            return Some(parents);
        }
        parents.push(current.clone().try_cast::<Node3D>().ok()?);
        node = current.get_parent();
    }
    None
}

/// Meshes making up the body under `node`: mesh instances and root CSG
/// shapes, skipping sprites, top level nodes and excluded classes.
fn find_geometry(node: &Gd<Node>, excluded: &[StringName], out: &mut Vec<Gd<GeometryInstance3D>>) {
    for child in node.get_children().iter_shared() {
        if child.clone().try_cast::<PixelSprite>().is_ok() {
            continue;
        }
        if child
            .clone()
            .try_cast::<Node3D>()
            .is_ok_and(|n| n.is_set_as_top_level())
        {
            continue;
        }
        if excluded.iter().any(|class| is_class(&child, class)) {
            continue;
        }
        if let Ok(csg) = child.clone().try_cast::<CsgShape3D>() {
            if csg.is_root_shape() {
                out.push(csg.upcast());
            }
        } else if let Ok(instance) = child.clone().try_cast::<MeshInstance3D>() {
            out.push(instance.upcast());
        }
        find_geometry(&child, excluded, out);
    }
}

/// Whether the node is of given class: a native class or a global script
/// class (`class_name`), including base classes.
pub fn is_class(node: &Gd<Node>, class: &StringName) -> bool {
    if class.is_empty() {
        return false;
    }
    let mut script: Option<Gd<Script>> = node.get_script();
    while let Some(current) = script {
        if current.get_global_name() == *class {
            return true;
        }
        script = current.get_base_script();
    }
    node.is_class(&class.to_string())
}
