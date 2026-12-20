//! [`PixelSpriteRenderer`]: draws chosen bodies as pixel art sprites.

use std::collections::HashMap;

use godot::classes::image::Format;
use godot::classes::notify::NodeNotification;
use godot::classes::{
    Curve, Engine, INode, Image, ImageTexture, Input, InputEvent, InputEventMouse, InputEventMouseMotion, Node3D,
    Texture2D, Time, Window,
};
use godot::prelude::*;

use crate::cache::{CacheRef, MAX_OUTLINE_WIDTH, Settings, SpriteCache};
use crate::sprite::{PixelSprite, is_class};

/// Process priority the renderer gets unless the scene sets one: after
/// other nodes (animations), so their changes show in the same frame.
const PROCESS_PRIORITY: i32 = 1000;

/// Draws 3D bodies as pixel art: adds a [PixelSprite] to every target under
/// its parent ([member target_class], [member target_group]), also to those
/// added later, removing the renderer draws their meshes again. Sprites of a
/// rotated camera or animated bodies are rendered again only every
/// [member update_interval] (all at once unless staggered; sprites out of
/// view wait until they may be seen), so animations look like frames of
/// pixel art. Every setting can be changed while running.
///
/// Sprites are rendered at [member pixels_per_unit] with white ambient light
/// only and lit in the world: the quad writes the body's depth and light
/// position, so it's lit, shadowed and intersects the world like the meshes.
/// The look adds an outline, darkens pixels behind depth edges, lightens
/// convex edges and posterizes light and colors.
///
/// Also hovers the target whose sprite is under the mouse
/// ([signal PixelSprite.hovered]), sprites are picked by their pixels
/// ([method PixelSprite.intersect_ray]), not by collision shapes.
#[derive(GodotClass)]
#[class(init, tool, base=Node)]
pub struct PixelSpriteRenderer {
    base: Base<Node>,

    /// Draws in the editor too (a [PixelSpriteIcon]'s renderer); other
    /// renderers do nothing there.
    pub(crate) in_editor: bool,

    /// Nodes of this class (native or `class_name`, including subclasses)
    /// under the renderer's parent are drawn as sprites.
    #[export]
    target_class: StringName,

    /// Nodes in this group under the renderer's parent are drawn as sprites
    /// too.
    #[export]
    #[init(val = StringName::from("pixel_sprite"))]
    target_group: StringName,

    /// Nodes of these classes under a target (and their children) aren't
    /// part of its body, e.g. effects played on it. Top level nodes never
    /// are.
    #[export]
    excluded_classes: PackedStringArray,

    /// Look for targets in the whole current scene instead of under the
    /// renderer's parent (also for nodes added later), e.g. for a renderer
    /// kept in a group of renderers.
    #[export]
    #[init(val = false)]
    global_search: bool,

    /// Hover the target whose sprite is the nearest under the mouse.
    #[export]
    #[init(val = true)]
    hover: bool,

    /// Seconds between updates of sprites after the camera rotated or a body
    /// animated.
    #[export]
    #[init(val = 0.7)]
    update_interval: f64,

    /// Part of [member update_interval] the updates of sprites are spread
    /// over (by target), 0 = all at once.
    #[export(range = (0., 1.))]
    update_stagger: f64,

    /// Seconds a sprite nobody shows is kept, so alternating frames of an
    /// animation aren't rendered again.
    #[export]
    #[init(val = 5.)]
    keep_time: f64,

    /// Megabytes of RAM the sprites expired after [member keep_time] may
    /// take: their images are kept there and uploaded again when their pose
    /// shows up, instead of being rendered again. The least recently used
    /// go first once it's full. 0 = no RAM cache. In page mode (see
    /// [member atlas_pages]) a page is read back (a stall) when its first
    /// sprite expires, once per page.
    #[export(range = (0., 2048., 1., or_greater))]
    #[init(val = 512.)]
    ram_cache_mb: f64,

    /// Seconds after its last use a sprite is kept in RAM (see
    /// [member ram_cache_mb]).
    #[export]
    #[init(val = 120.)]
    ram_keep_time: f64,

    /// Render sprites into atlas pages they're drawn from even where they
    /// could be copied on the GPU into textures of their own. Without a
    /// RenderingDevice on the main thread (Compatibility renderer, separate
    /// render thread) pages are always used. Pages are read back from the GPU
    /// (a stall) only for picking ([method PixelSprite.intersect_ray], hover),
    /// once per page.
    #[export]
    atlas_pages: bool,

    /// Milliseconds of setup per frame after which a render pass opens no
    /// further atlas page (page mode, see [member atlas_pages]): sprites
    /// beyond it wait for the next frame. Bodies in view are rendered first.
    /// 0: no limit. Only the setup on the CPU is measured; drawing the pages
    /// costs about as much again on the GPU.
    #[export(range = (0., 100., 0.5, or_greater))]
    #[init(val = 8.)]
    pass_budget_ms: f64,

    /// Process frame of [method Node._ready], see [method get_pending_in_view].
    ready_frame: u64,
    started: bool,

    /// Resolution of sprites: pixels per world unit.
    #[export_group(name = "Rendering")]
    #[export(range = (1., 128., 1., or_greater))]
    #[init(val = 32.)]
    pixels_per_unit: f64,

    /// Number of directions around a body its sprites are drawn from (like
    /// sprite sheets with 8 directions), 0 = exactly from the camera.
    #[export(range = (0., 64.))]
    view_angles: i32,

    /// Move sprites by whole pixels on a grid fixed in the world.
    #[export]
    snap_to_pixels: bool,

    /// Dither semi-transparent surfaces, otherwise cut them at a half.
    #[export]
    #[init(val = true)]
    alpha_dither: bool,

    /// World units the written depth is moved toward the camera, so feet
    /// aren't hidden by the ground they stand on.
    #[export]
    #[init(val = 0.03)]
    depth_bias: f64,

    /// Alpha below 1 dithers the outline.
    #[export_group(name = "Outline")]
    #[export]
    #[init(val = Color::BLACK)]
    outline_color: Color,

    /// Pixels (of the screen or the sprite, see
    /// [member outline_in_screen_pixels]), 0 = no outline.
    #[export(range = (0., 3.))]
    #[init(val = 1)]
    outline_width: i32,

    /// Outline and inner outline (depth edges) widths are in pixels of the
    /// screen instead of the sprite, so they're as thin as the screen allows
    /// at any zoom and sprite resolution.
    #[export]
    #[init(val = true)]
    outline_in_screen_pixels: bool,

    /// Whether pixels diagonal to the body are outlined (square instead of
    /// rounded outline).
    #[export]
    outline_corners: bool,

    /// Outline colored by the body next to it instead of
    /// [member outline_color] (selective outline).
    #[export(range = (0., 1.))]
    outline_tint: f64,

    /// Brightness of the tinted outline relative to the body.
    #[export(range = (0., 1.))]
    #[init(val = 0.35)]
    outline_tint_shade: f64,

    /// How much pixels behind a depth edge inside a body are darkened.
    #[export_group(name = "Edges")]
    #[export(range = (0., 1.))]
    #[init(val = 0.5)]
    inner_outline: f64,

    /// Depth difference (world units) of neighbouring pixels being an edge.
    #[export]
    #[init(val = 0.12)]
    depth_edge: f64,

    /// How much convex edges between faces are lightened (relative to their
    /// color).
    #[export(range = (0., 2.))]
    #[init(val = 0.5)]
    edge_highlight: f64,

    /// Difference of normals (1 - dot) of neighbouring pixels being a convex
    /// edge.
    #[export(range = (0., 1.))]
    #[init(val = 0.3)]
    normal_edge: f64,

    /// Light levels on sprites, 0 = smooth light.
    #[export_group(name = "Light")]
    #[export(range = (0., 8.))]
    #[init(val = 3)]
    light_steps: i32,

    /// Dither between the light levels instead of hard bands.
    #[export]
    light_dither: bool,

    /// Light a whole sprite pixel the same (shadow edges follow sprite
    /// pixels).
    #[export]
    #[init(val = true)]
    pixel_light: bool,

    /// How much shadows darken sprites.
    #[export(range = (0., 1.))]
    #[init(val = 1.)]
    shadow_strength: f64,

    /// Maps the light level (0 to 1, after [member light_steps]) to a light
    /// color, e.g. a GradientTexture1D going from blue shadows to warm light.
    #[export]
    light_ramp: Option<Gd<Texture2D>>,

    /// The body's own color added regardless of light (readable in the
    /// dark).
    #[export(range = (0., 1.))]
    self_light: f64,

    /// Light added on the body's edge facing [member rim_direction], alpha
    /// is the strength.
    #[export]
    #[init(val = Color::from_rgba(1., 1., 1., 0.))]
    rim_color: Color,

    /// Side of the rim light in sprite pixels (y down, e.g. (-1, -1) = top
    /// left).
    #[export]
    #[init(val = Vector2i::new(0, -1))]
    rim_direction: Vector2i,

    #[export_group(name = "Color")]
    #[export(range = (0., 2.))]
    #[init(val = 1.)]
    saturation: f64,

    /// Levels of each color channel, 0 = no posterization.
    #[export(range = (0., 32.))]
    color_levels: i32,

    /// Colors are snapped to the nearest color of the first row of this
    /// image (instead of [member color_levels]).
    #[export]
    palette: Option<Gd<Texture2D>>,

    /// Light over the whole highlighted body, see
    /// [method PixelSprite.set_highlight].
    #[export_group(name = "Highlight")]
    #[export(range = (0., 1.))]
    #[init(val = 0.25)]
    highlight_fill: f64,

    /// Light along the highlighted body's silhouette.
    #[export(range = (0., 1.))]
    #[init(val = 0.75)]
    highlight_rim: f64,

    /// Part of the highlight light that pulses.
    #[export(range = (0., 1.))]
    #[init(val = 0.35)]
    highlight_pulse: f64,

    #[export]
    #[init(val = 4.)]
    highlight_pulse_speed: f64,

    /// How much the silhouette light is lightened toward white.
    #[export(range = (0., 1.))]
    #[init(val = 0.5)]
    highlight_whiten: f64,

    /// Radius of the circle around [member see_through_origin] in which
    /// sprites with [member PixelSprite.see_through] fade out, in world units
    /// measured at the circle center's depth. 0 disables it.
    #[export_group(name = "See Through")]
    #[export(range = (0., 5., 0.05, or_greater))]
    #[init(val = 0.9)]
    see_through_radius: f64,

    /// Height of the circle's center above [member see_through_origin], e.g.
    /// the middle of the player's body.
    #[export(range = (0., 2., 0.05, or_greater))]
    #[init(val = 0.4)]
    see_through_center_height: f64,

    /// Opacity of the sprites in the circle's center (dithered).
    #[export(range = (0., 1., 0.01))]
    #[init(val = 0.2)]
    see_through_opacity: f64,

    /// Outer part of [member see_through_radius] over which the sprites fade
    /// from fully opaque to [member see_through_opacity] (dithered); inside
    /// it they are at that opacity.
    #[export(range = (0.01, 1., 0.01))]
    #[init(val = 0.35)]
    see_through_edge: f64,

    /// Opacity of the sprites (y, 0 to 1) by their distance from the
    /// circle's center as a part of [member see_through_radius] (x, 0 to 1),
    /// dithered. Replaces [member see_through_opacity] and
    /// [member see_through_edge] when set. Edits apply at once.
    #[export]
    see_through_curve: Option<Gd<Curve>>,

    /// Floor point (e.g. under the player) that sprites with
    /// [member PixelSprite.see_through] shouldn't hide: their pixels higher
    /// than it and in front of the circle's center (see
    /// [member see_through_center_height]) fade out within
    /// [member see_through_radius] around it on screen. Disabled until set.
    /// Cheap to set every frame.
    #[var(set = set_see_through_origin)]
    see_through_origin: Vector3,

    see_through_active: bool,

    cache: Option<CacheRef>,

    /// Sprites by their targets.
    sprites: HashMap<InstanceId, Gd<PixelSprite>>,

    /// Seconds the renderer runs, updates of sprites are scheduled by it.
    time: f64,

    /// Last update_interval slot each sprite was updated in.
    update_slots: HashMap<InstanceId, i64>,

    /// Mouse position over the scene, None when it's over the GUI or outside.
    mouse_position: Option<Vector2>,

    hovered: Option<Gd<PixelSprite>>,

    /// Whether settings changed since they were passed to the cache.
    settings_dirty: bool,

    /// Whether the default process priority was set, see
    /// [`PROCESS_PRIORITY`].
    priority_set: bool,

    /// Target class and group the sprites were added for.
    targets: Option<(StringName, StringName)>,
}

#[godot_api]
impl PixelSpriteRenderer {
    /// Sprite drawing given node, null if it isn't drawn as a sprite.
    #[func]
    pub fn get_sprite(&self, target: Gd<Node3D>) -> Option<Gd<PixelSprite>> {
        self.sprites
            .get(&target.instance_id())
            .filter(|sprite| sprite.is_instance_valid())
            .cloned()
    }

    /// Re-apply all settings in the next process, e.g. after the
    /// [member see_through_curve] changed.
    #[func]
    fn mark_settings_dirty(&mut self) {
        self.settings_dirty = true;
    }

    #[func]
    pub fn set_see_through_origin(&mut self, origin: Vector3) {
        self.see_through_origin = origin;
        let activated = !self.see_through_active;
        self.see_through_active = true;
        if activated {
            self.settings_dirty = true;
        } else if let Some(cache) = &self.cache {
            // only this parameter, not all the settings
            cache
                .borrow_mut()
                .set_style_value("see_through_origin".into(), origin.to_variant());
        }
    }

    /// All sprites the renderer added.
    #[func]
    pub fn get_sprites(&self) -> Array<Gd<PixelSprite>> {
        self.sprites
            .values()
            .filter(|s| s.is_instance_valid())
            .cloned()
            .collect()
    }

    /// The target hovered by the mouse, null if none is.
    #[func]
    pub fn get_hovered(&self) -> Option<Gd<Node3D>> {
        self.hovered
            .as_ref()
            .filter(|sprite| sprite.is_instance_valid())
            .and_then(|sprite| sprite.bind().get_target())
    }

    /// Number of rendered sprites in the cache (shown or kept).
    #[func]
    pub fn get_cached_sprite_count(&self) -> i64 {
        self.cache.as_ref().map_or(0, |cache| cache.borrow().len() as i64)
    }

    /// Counters of the rendering work done so far (for profiling): `frames`
    /// processed and milliseconds the renderer spent in them (`process_ms`,
    /// checking and capturing poses), atlas `passes`, `sprites` rendered,
    /// milliseconds spent setting up passes (`setup_ms`), copying or reading
    /// back sprites (`read_ms`), creating materials (`finish_ms`) and posing
    /// skinned meshes (`skin_ms`), the last `atlas` size, atlas `pages`
    /// created, `pages_reused` from the pool, `live_pages`, sprites `moved`
    /// out of mostly empty pages and `reads` of pages (for picking or the RAM
    /// cache), whether sprites are copied on the GPU (`gpu_copy`, otherwise
    /// atlas pages are used), and of the RAM cache (see
    /// [member ram_cache_mb]): sprites `stored` in it, `restored` from it
    /// and `ram_dropped` from it, milliseconds spent storing (`store_ms`,
    /// page reads included) and restoring (`restore_ms`), and the sprites
    /// in it now (`ram_sprites`, `ram_mb`).
    #[func]
    pub fn get_render_stats(&self) -> VarDictionary {
        self.cache
            .as_ref()
            .map_or_else(VarDictionary::new, |cache| cache.borrow().stats())
    }

    /// Number of sprites of bodies in view (when they were requested) not
    /// rendered yet; -1 until the renderer has updated the sprites it found
    /// at its start. 0 once a scene's first view can show (e.g. to lift a
    /// loading screen).
    #[func]
    pub fn get_pending_in_view(&self) -> i32 {
        if !self.started {
            return -1;
        }
        self.cache
            .as_ref()
            .map_or(0, |cache| cache.borrow().pending_in_view() as i32)
    }

    /// Whether the node is drawn by the renderer when it's under its parent.
    #[func]
    pub fn is_target(&self, node: Gd<Node>) -> bool {
        (!self.target_group.is_empty() && node.is_in_group(&self.target_group)) || is_class(&node, &self.target_class)
    }

    #[func]
    fn _on_node_added(&mut self, node: Gd<Node>) {
        if self.base().is_ancestor_of(&node) {
            // own atlas viewports
            return;
        }
        let in_search_root = self.search_root().is_some_and(|root| root.is_ancestor_of(&node));
        if in_search_root && self.is_target(node.clone()) {
            if let Ok(target) = node.try_cast::<Node3D>() {
                self.attach_deferred(vec![target]);
            }
        } else {
            self._invalidate_geometry(node);
        }
    }

    /// Let the sprite of the target the node was added under or removed from
    /// scan its meshes again.
    #[func]
    fn _invalidate_geometry(&mut self, node: Gd<Node>) {
        if node.clone().try_cast::<PixelSprite>().is_ok() || self.sprites.is_empty() {
            return;
        }
        let mut parent = node.get_parent();
        while let Some(current) = parent {
            if let Some(sprite) = self.sprites.get_mut(&current.instance_id()) {
                if sprite.is_instance_valid() {
                    sprite.bind_mut().invalidate_geometry();
                }
                return;
            }
            parent = current.get_parent();
        }
    }
}

#[godot_api]
impl INode for PixelSpriteRenderer {
    fn enter_tree(&mut self) {
        if self.inactive() {
            return;
        }
        if !self.priority_set {
            // after animations and everything moving bodies, so a pose
            // shows in the frame it's set (unless changed in the scene)
            self.priority_set = true;
            if self.base().get_process_priority() == 0 {
                self.base_mut().set_process_priority(PROCESS_PRIORITY);
            }
        }
    }

    fn ready(&mut self) {
        if self.inactive() {
            return;
        }
        // sprites are attached at the end of this frame, updated in the next
        self.ready_frame = Engine::singleton().get_process_frames();
        self.started = false;
        let cache = SpriteCache::create(self.settings());
        let viewports = cache.borrow().nodes();
        self.cache = Some(cache);
        self.apply_settings();
        let this = self.to_gd();
        let mut tree = self.base().get_tree();
        tree.connect("node_added", &Callable::from_object_method(&this, "_on_node_added"));
        tree.connect(
            "node_removed",
            &Callable::from_object_method(&this, "_invalidate_geometry"),
        );
        let targets = self.find_targets();
        let mut base = self.base_mut();
        for viewport in viewports {
            base.add_child(&viewport);
        }
        drop(base);
        self.attach_deferred(targets);
    }

    fn exit_tree(&mut self) {
        if self.inactive() {
            return;
        }
        let this = self.to_gd();
        let mut tree = self.base().get_tree();
        for (signal, method) in [
            ("node_added", "_on_node_added"),
            ("node_removed", "_invalidate_geometry"),
        ] {
            let callable = Callable::from_object_method(&this, method);
            if tree.is_connected(signal, &callable) {
                tree.disconnect(signal, &callable);
            }
        }
        let sprites: Vec<Gd<PixelSprite>> = self.sprites.drain().map(|(_, sprite)| sprite).collect();
        self.update_slots.clear();
        let hovered = self.hovered.take();
        let viewports = self.cache.take().map(|cache| {
            let mut cache = cache.borrow_mut();
            cache.shutdown();
            cache.nodes()
        });
        let mut base = self.base_mut();
        // set up again if it enters the tree again
        base.request_ready();
        for mut viewport in viewports.into_iter().flatten() {
            viewport.queue_free();
        }
        if let Some(hovered) = hovered.filter(|sprite| sprite.is_instance_valid()) {
            hovered.signals().hovered().emit(false);
        }
        for mut sprite in sprites {
            if sprite.is_instance_valid() {
                sprite.queue_free();
            }
        }
    }

    fn process(&mut self, delta: f64) {
        if self.inactive() {
            return;
        }
        let start = Time::singleton().get_ticks_usec();
        self.process_sprites(delta);
        if let Some(cache) = &self.cache {
            cache
                .borrow_mut()
                .add_process_time(Time::singleton().get_ticks_usec() - start);
        }
    }

    fn input(&mut self, event: Gd<InputEvent>) {
        if self.inactive() {
            return;
        }
        if event.try_cast::<InputEventMouseMotion>().is_ok() {
            // over the scene again in unhandled_input unless the GUI takes it
            self.mouse_position = None;
        }
    }

    fn unhandled_input(&mut self, event: Gd<InputEvent>) {
        if self.inactive() {
            return;
        }
        if let Ok(mouse) = event.try_cast::<InputEventMouse>() {
            self.mouse_position = Some(mouse.get_position());
        }
    }

    fn on_notification(&mut self, what: NodeNotification) {
        if what == NodeNotification::WM_MOUSE_EXIT {
            self.mouse_position = None;
        }
    }

    fn on_set(&mut self, property: StringName, value: Variant) -> bool {
        if property == "see_through_curve" {
            // the curve's own edits re-apply the settings too
            let callable = self.to_gd().callable("mark_settings_dirty");
            if let Some(mut old) = self.see_through_curve.clone()
                && old.is_connected("changed", &callable)
            {
                old.disconnect("changed", &callable);
            }
            if let Ok(mut curve) = value.try_to::<Gd<Curve>>() {
                curve.connect("changed", &callable);
            }
        }
        // the setting itself is stored by the default setter, the origin
        // (set every frame) only updates its own parameter
        if property != "see_through_origin" {
            self.settings_dirty = true;
        }
        false
    }
}

impl PixelSpriteRenderer {
    /// In the editor, unless it draws there ([member in_editor]): renderers
    /// in edited scenes do nothing.
    fn inactive(&self) -> bool {
        !self.in_editor && Engine::singleton().is_editor_hint()
    }

    /// Update due sprites and the hover.
    fn process_sprites(&mut self, delta: f64) {
        if self.settings_dirty {
            self.apply_settings();
        }
        self.time += delta;
        self.sprites
            .retain(|_, sprite| sprite.is_instance_valid() && sprite.is_inside_tree());
        let sprites = &self.sprites;
        self.update_slots.retain(|id, _| sprites.contains_key(id));
        let camera = self.base().get_viewport().and_then(|v| v.get_camera_3d());
        let frustum: Vec<Plane> = camera
            .as_ref()
            .map(|c| c.get_frustum().iter_shared().collect())
            .unwrap_or_default();
        let mut due = Vec::new();
        for (id, sprite) in &self.sprites {
            // updated once it may be seen again
            if !sprite.bind().in_frustum(&frustum) {
                continue;
            }
            let slot = (self.time / self.update_interval.max(0.001) + phase(*id) * self.update_stagger).floor() as i64;
            if self.update_slots.get(id) != Some(&slot) {
                self.update_slots.insert(*id, slot);
                due.push(sprite.clone());
            }
        }
        let hovered = self.find_hovered();
        let previous = std::mem::replace(&mut self.hovered, hovered.clone());
        if let Some(cache) = self.cache.clone() {
            let mut cache = cache.borrow_mut();
            cache.set_view(frustum.clone());
            cache.process(delta);
        }
        let all: Vec<Gd<PixelSprite>> = self.sprites.values().cloned().collect();
        // the sprites found at the start get updated in this frame's loop
        if Engine::singleton().get_process_frames() > self.ready_frame {
            self.started = true;
        }
        // sprites may call back into the tree (and the renderer) from here
        let _base = self.base_mut();
        for mut sprite in all {
            sprite.bind_mut().refresh();
        }
        for mut sprite in due {
            sprite.bind_mut().update_sprite();
        }
        if previous != hovered {
            if let Some(previous) = previous.filter(|sprite| sprite.is_instance_valid()) {
                previous.signals().hovered().emit(false);
            }
            if let Some(hovered) = hovered {
                hovered.signals().hovered().emit(true);
            }
        }
    }

    fn settings(&self) -> Settings {
        Settings {
            pixels_per_unit: self.pixels_per_unit as f32,
            view_angles: self.view_angles.max(0),
            outline_width: self.outline_width.clamp(0, MAX_OUTLINE_WIDTH),
            outline_corners: self.outline_corners,
            outline_in_screen_pixels: self.outline_in_screen_pixels,
            snap_to_pixels: self.snap_to_pixels,
            keep_time: self.keep_time,
            ram_bytes: (self.ram_cache_mb.max(0.) * 1024. * 1024.) as u64,
            ram_keep_time: self.ram_keep_time,
            pass_budget_usec: (self.pass_budget_ms.max(0.) * 1000.) as u64,
            atlas_pages: self.atlas_pages,
            excluded_classes: self.excluded_classes.as_slice().iter().map(StringName::from).collect(),
        }
    }

    /// Pass the settings to the cache and the look to its sprites.
    fn apply_settings(&mut self) {
        let see_through_curve = self.see_through_curve.as_ref().and_then(bake_see_through_curve);
        self.settings_dirty = false;
        let Some(cache) = self.cache.clone() else {
            return;
        };
        let settings = self.settings();
        let excluded_changed = cache.borrow().settings.excluded_classes != settings.excluded_classes;
        let targets = (self.target_class.clone(), self.target_group.clone());
        let retarget = self.targets.as_ref().is_some_and(|last| *last != targets);
        self.targets = Some(targets);
        let style: Vec<(StringName, Variant)> = vec![
            ("snap_to_pixels".into(), self.snap_to_pixels.to_variant()),
            ("alpha_dither".into(), self.alpha_dither.to_variant()),
            ("depth_bias".into(), self.depth_bias.to_variant()),
            ("outline_color".into(), self.outline_color.to_variant()),
            ("outline_width".into(), settings.outline_width.to_variant()),
            ("outline_corners".into(), self.outline_corners.to_variant()),
            (
                "outline_in_screen_pixels".into(),
                self.outline_in_screen_pixels.to_variant(),
            ),
            ("outline_tint".into(), self.outline_tint.to_variant()),
            ("outline_tint_shade".into(), self.outline_tint_shade.to_variant()),
            ("inner_outline".into(), self.inner_outline.to_variant()),
            ("depth_edge".into(), self.depth_edge.to_variant()),
            ("edge_highlight".into(), self.edge_highlight.to_variant()),
            ("normal_edge".into(), self.normal_edge.to_variant()),
            ("light_steps".into(), (self.light_steps as f64).to_variant()),
            ("light_dither".into(), self.light_dither.to_variant()),
            ("pixel_light".into(), self.pixel_light.to_variant()),
            ("shadow_strength".into(), self.shadow_strength.to_variant()),
            ("light_ramp".into(), self.light_ramp.to_variant()),
            ("use_light_ramp".into(), self.light_ramp.is_some().to_variant()),
            ("self_light".into(), self.self_light.to_variant()),
            ("rim_color".into(), self.rim_color.to_variant()),
            ("rim_direction".into(), self.rim_direction.to_variant()),
            ("saturation".into(), self.saturation.to_variant()),
            ("color_levels".into(), (self.color_levels as f64).to_variant()),
            ("palette".into(), self.palette.to_variant()),
            ("use_palette".into(), self.palette.is_some().to_variant()),
            ("highlight_fill".into(), self.highlight_fill.to_variant()),
            ("highlight_rim".into(), self.highlight_rim.to_variant()),
            ("highlight_pulse".into(), self.highlight_pulse.to_variant()),
            ("highlight_pulse_speed".into(), self.highlight_pulse_speed.to_variant()),
            ("highlight_whiten".into(), self.highlight_whiten.to_variant()),
            (
                "see_through_enabled".into(),
                (self.see_through_active && self.see_through_radius > 0.).to_variant(),
            ),
            ("see_through_origin".into(), self.see_through_origin.to_variant()),
            ("see_through_radius".into(), self.see_through_radius.to_variant()),
            (
                "see_through_center_height".into(),
                self.see_through_center_height.to_variant(),
            ),
            ("see_through_opacity".into(), self.see_through_opacity.to_variant()),
            ("see_through_edge".into(), self.see_through_edge.to_variant()),
            ("use_see_through_curve".into(), see_through_curve.is_some().to_variant()),
            ("see_through_curve".into(), see_through_curve.to_variant()),
        ];
        let mut cache = cache.borrow_mut();
        cache.settings = settings;
        cache.set_style(style);
        drop(cache);
        if excluded_changed {
            for sprite in self.sprites.values_mut() {
                if sprite.is_instance_valid() {
                    sprite.bind_mut().invalidate_geometry();
                }
            }
        }
        if retarget {
            self.retarget();
        }
    }

    /// Attach sprites to the targets at the end of the frame (adding
    /// children may be blocked now).
    fn attach_deferred(&self, targets: Vec<Gd<Node3D>>) {
        if targets.is_empty() {
            return;
        }
        let this = self.to_gd();
        Callable::from_fn("PixelSpriteRenderer.attach", move |_| {
            if !this.is_instance_valid() {
                return;
            }
            let mut renderer = this.clone();
            let mut renderer = renderer.bind_mut();
            for target in targets.iter().filter(|target| target.is_instance_valid()) {
                renderer.attach(target.clone());
            }
        })
        .call_deferred(&[]);
    }

    /// Remove sprites of nodes no longer targets, add them to new ones
    /// (target_class or target_group changed).
    fn retarget(&mut self) {
        let stale: Vec<InstanceId> = self
            .sprites
            .iter()
            .filter(|(_, sprite)| {
                !sprite.is_instance_valid()
                    || !sprite
                        .bind()
                        .get_target()
                        .is_some_and(|target| self.is_target(target.upcast()))
            })
            .map(|(id, _)| *id)
            .collect();
        let mut removed = Vec::new();
        for id in stale {
            if let Some(sprite) = self.sprites.remove(&id) {
                removed.push(sprite);
            }
        }
        let targets = self.find_targets();
        self.attach_deferred(targets);
        let _base = self.base_mut();
        for mut sprite in removed.into_iter().filter(|sprite| sprite.is_instance_valid()) {
            sprite.queue_free();
        }
    }

    /// The node targets are looked for under: the renderer's parent, or with
    /// [member global_search] the current scene (the tree's root while there
    /// is none).
    fn search_root(&self) -> Option<Gd<Node>> {
        if self.global_search {
            let tree = self.base().get_tree();
            // `.into()`: `get_root()` is an Option with the prebuilt API
            let root: Option<Gd<Window>> = tree.get_root().into();
            tree.get_current_scene().or_else(|| root.map(Gd::upcast))
        } else {
            self.base().get_parent()
        }
    }

    /// Targets under the search root.
    fn find_targets(&self) -> Vec<Gd<Node3D>> {
        let mut out = Vec::new();
        if let Some(root) = self.search_root() {
            self.collect_targets(&root, &mut out);
        }
        out
    }

    fn collect_targets(&self, node: &Gd<Node>, out: &mut Vec<Gd<Node3D>>) {
        for child in node.get_children().iter_shared() {
            if child == self.to_gd().upcast::<Node>() {
                continue;
            }
            if self.is_target(child.clone())
                && let Ok(target) = child.clone().try_cast::<Node3D>()
            {
                out.push(target);
            }
            self.collect_targets(&child, out);
        }
    }

    /// Add a sprite to the target, or take over the one it has.
    fn attach(&mut self, mut target: Gd<Node3D>) {
        let Some(cache) = self.cache.clone() else {
            return;
        };
        if !target.is_inside_tree() {
            return;
        }
        let existing = target
            .get_children()
            .iter_shared()
            .find_map(|child| child.try_cast::<PixelSprite>().ok());
        if let Some(mut sprite) = existing {
            sprite.bind_mut().adopt(cache);
            self.sprites.insert(target.instance_id(), sprite);
            return;
        }
        let sprite = PixelSprite::create(cache);
        self.sprites.insert(target.instance_id(), sprite.clone());
        let _base = self.base_mut();
        target.add_child(&sprite);
    }

    /// The sprite nearest under the mouse.
    fn find_hovered(&mut self) -> Option<Gd<PixelSprite>> {
        if !self.hover || Input::singleton().is_emulating_touch_from_mouse() {
            return None;
        }
        let position = self.mouse_position?;
        let camera = self.base().get_viewport()?.get_camera_3d()?;
        let origin = camera.project_ray_origin(position);
        let direction = camera.project_ray_normal(position);
        let mut nearest = f64::INFINITY;
        let mut hovered = None;
        for sprite in self.sprites.values_mut() {
            let distance = sprite.bind_mut().intersect_ray(origin, direction);
            if distance < nearest {
                nearest = distance;
                hovered = Some(sprite.clone());
            }
        }
        hovered
    }
}

/// Fraction of update_interval the sprite's updates are delayed by when
/// staggered, fixed per target.
fn phase(id: InstanceId) -> f64 {
    let hash = (id.to_i64() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 54;
    hash as f64 / 1024.
}

/// Width of the texture a see-through curve is baked into.
const SEE_THROUGH_CURVE_WIDTH: usize = 256;

/// `curve` sampled over 0..1 into a one row R8 texture (float textures
/// can't be filtered on WebGL 2).
fn bake_see_through_curve(curve: &Gd<Curve>) -> Option<Gd<ImageTexture>> {
    let data: Vec<u8> = (0..SEE_THROUGH_CURVE_WIDTH)
        .map(|i| {
            let x = i as f32 / (SEE_THROUGH_CURVE_WIDTH - 1) as f32;
            (curve.sample_baked(x).clamp(0., 1.) * 255.).round() as u8
        })
        .collect();
    let image = Image::create_from_data(
        SEE_THROUGH_CURVE_WIDTH as i32,
        1,
        false,
        Format::R8,
        &PackedByteArray::from(data.as_slice()),
    )?;
    ImageTexture::create_from_image(&image)
}
