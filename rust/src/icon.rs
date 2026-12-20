//! [`PixelSpriteIcon`]: a single sprite of a body rendered to an image.

use godot::classes::camera_3d::{KeepAspect, ProjectionType};
use godot::classes::environment::{AmbientSource, BgMode};
use godot::classes::object::ConnectFlags;
use godot::classes::sub_viewport::UpdateMode;
use godot::classes::{
    AnimationPlayer, Camera3D, ClassDb, DirectionalLight3D, Engine, Environment, ISubViewport, Image, ImageTexture,
    Mesh, MeshInstance3D, Node3D, PackedScene, RenderingServer, SceneTree, SubViewport, Window, WorldEnvironment,
};
use godot::prelude::*;

use crate::renderer::PixelSpriteRenderer;
use crate::sprite::PixelSprite;

/// Group of the body, the icon's renderer draws only it.
const ICON_GROUP: &str = "pixel_sprite_icon";

/// Pixels per unit of the first render, finding the body's size when
/// [member PixelSpriteIcon.pixels_per_unit] is 0.
const MEASURE_PIXELS_PER_UNIT: f32 = 64.;

/// Size in pixels of the body's bounds in the render measuring it (fitting
/// it into the image).
const MEASURE_PIXELS: f32 = 320.;

/// Frames drawn after which an icon that couldn't be rendered gives up.
const TIMEOUT_FRAMES: i32 = 120;

/// One sprite of a body rendered to an image, e.g. an inventory icon: the
/// body (a scene, a node or meshes) is put alone into a world of its own
/// (a transparent [SubViewport] with an orthogonal camera, a light and
/// ambient light) and drawn by a [PixelSpriteRenderer] there, so it looks
/// like the sprites in the game. Rendering takes a few frames:
/// [signal finished] gives the image, then the icon frees itself (and the
/// body).
///
/// [codeblock]
/// var icon := PixelSpriteIcon.render(load("res://axe.glb"), Vector2i(48, 48))
/// var image: Image = await icon.finished
/// [/codeblock]
///
/// Set the properties before it enters the tree (or use [method render]).
/// Works in the editor too (an editor plugin's previews).
#[derive(GodotClass)]
#[class(init, tool, base=SubViewport)]
pub struct PixelSpriteIcon {
    base: Base<SubViewport>,

    /// What is drawn: a [PackedScene] (instanced), a [Node3D] (taken over
    /// and freed with the icon), a [Mesh] or an array of meshes.
    #[export]
    body: Variant,

    /// Horizontal angle of the view in degrees: 0 looks at the body's front
    /// (from +Z), 90 from its right side (+X).
    #[export(range = (-180., 180., 1.))]
    #[init(val = 0.)]
    yaw: f32,

    /// Angle of the view down onto the body in degrees.
    #[export(range = (-89., 89., 1.))]
    #[init(val = 30.)]
    pitch: f32,

    /// Sprite pixels per world unit, 0 = as big as fits into the image
    /// (minus [member padding]).
    #[export]
    #[init(val = 0.)]
    pixels_per_unit: f32,

    /// Empty pixels kept around the body when fitting it.
    #[export]
    #[init(val = 2)]
    padding: i32,

    /// Scale of the body: multiplies the pixels per unit (the fitted ones
    /// rounded down to whole pixels); above 1 the body is bigger than the
    /// image and cut off at its edges.
    #[export(range = (0.1, 8., 0.01, or_greater))]
    #[init(val = 1.)]
    zoom: f32,

    /// The body moved from the middle of the image, in image pixels (x to
    /// the right, y down).
    #[export]
    offset: Vector2i,

    /// Animation played on the body's first [AnimationPlayer], shown at
    /// [member animation_time] (empty: the body as it is, e.g. rest pose).
    #[export]
    animation: StringName,

    #[export]
    animation_time: f64,

    /// Renderer whose settings (look, outline, light steps, ...) are copied,
    /// null = the defaults.
    #[export]
    renderer_settings: Option<Gd<PixelSpriteRenderer>>,

    /// Outline of the sprite ([member PixelSprite.outline_color]).
    #[export]
    #[init(val = Color::from_rgba(1., 1., 1., 0.))]
    outline_color: Color,

    #[export]
    #[init(val = 1.)]
    light_energy: f32,

    #[export]
    #[init(val = 0.6)]
    ambient_energy: f32,

    /// The rendered image (after [signal finished]).
    image: Option<Gd<Image>>,

    target: Option<Gd<Node3D>>,
    sprite: Option<Gd<PixelSprite>>,
    camera: Option<Gd<Camera3D>>,
    renderer: Option<Gd<PixelSpriteRenderer>>,
    /// Pixels per unit of the render being waited for.
    final_ppu: f32,
    /// Rendering the body to measure it (fitting it into the image).
    measuring: bool,
    /// The measuring render's scale was chosen from the body's bounds.
    measure_scaled: bool,
    /// Waiting for the frame showing the sprite to be drawn.
    capturing: bool,
    frames: i32,
    /// [method Engine.get_frames_drawn] when [member frames] last counted.
    last_drawn: i32,
    /// Size of the image.
    size: Vector2i,
}

#[godot_api]
impl PixelSpriteIcon {
    /// Emitted with the rendered image (RGBA8, transparent background; null
    /// if nothing could be rendered), after which the icon frees itself.
    #[signal]
    fn finished(image: Option<Gd<Image>>);

    /// Render an icon of `body` (see [member body]) of `size` pixels: the
    /// icon is added to the scene tree's root and emits [signal finished].
    #[func]
    fn render(body: Variant, size: Vector2i) -> Gd<Self> {
        let mut icon = Self::new_alloc();
        icon.bind_mut().body = body;
        icon.set_size(size);
        let tree = Engine::singleton()
            .get_main_loop()
            .and_then(|main| main.try_cast::<SceneTree>().ok());
        // `.into()`: `get_root()` is an Option with the prebuilt API
        // (native), a plain Gd with api-custom (the wasm build)
        #[allow(clippy::useless_conversion)]
        let root: Option<Gd<Window>> = tree.and_then(|tree| tree.get_root().into());
        match root {
            Some(mut root) => {
                root.call_deferred("add_child", &[icon.to_variant()]);
            }
            None => {
                godot_error!("PixelSpriteIcon.render needs a SceneTree");
            }
        }
        icon
    }

    /// The rendered image, null until [signal finished].
    #[func]
    fn get_image(&self) -> Option<Gd<Image>> {
        self.image.clone()
    }

    /// The rendered image as a texture, null until [signal finished].
    #[func]
    fn get_texture_2d(&self) -> Option<Gd<ImageTexture>> {
        self.image.as_ref().and_then(ImageTexture::create_from_image)
    }

    #[func]
    fn _capture(&mut self) {
        self.capturing = false;
        let image = self.base().get_texture().and_then(|texture| texture.get_image());
        let Some(mut image) = image else {
            self.finish(None);
            return;
        };
        image.convert(godot::classes::image::Format::RGBA8);
        let used = image.get_used_rect();
        if self.measuring {
            // the body's size in world units: as big as fits
            self.measuring = false;
            let size = self.size;
            let body = Vector2::new(used.size.x.max(1) as f32, used.size.y.max(1) as f32) / self.final_ppu;
            let room = (size - Vector2i::ONE * 2 * self.padding).coord_max(Vector2i::ONE);
            let fit = (room.x as f32 / body.x).min(room.y as f32 / body.y);
            let fit = (fit * self.zoom.max(0.01)).floor().max(1.);
            self.final_ppu = fit;
            if let Some(renderer) = &mut self.renderer {
                renderer.set("pixels_per_unit", &fit.to_variant());
            }
            return;
        }
        // the body in the middle (whatever its bounding box was, whole
        // pixels) plus the offset, cut to the image's size
        let size = self.size;
        let Some(mut centered) = Image::create_empty(size.x, size.y, false, godot::classes::image::Format::RGBA8)
        else {
            self.finish(Some(image));
            return;
        };
        let at = (size - used.size) / 2 + self.offset;
        // blit_rect wants the destination inside the image: cut the source
        let start = at.coord_max(Vector2i::ZERO);
        let end = (at + used.size).coord_min(size);
        if end.x > start.x && end.y > start.y {
            let source = Rect2i::new(used.position + (start - at), end - start);
            centered.blit_rect(&image, source, start);
        }
        self.finish(Some(centered));
    }
}

#[godot_api]
impl ISubViewport for PixelSpriteIcon {
    fn ready(&mut self) {
        let size = self.base().get_size().coord_max(Vector2i::ONE);
        {
            let mut base = self.base_mut();
            base.set_size(size);
            base.set_use_own_world_3d(true);
            base.set_transparent_background(true);
            base.set_update_mode(UpdateMode::ALWAYS);
            base.set_process_priority(2000);
        }
        let Some(mut target) = self.create_target() else {
            godot_error!("PixelSpriteIcon: body must be a PackedScene, Node3D, Mesh or array of meshes");
            self.finish(None);
            return;
        };
        target.add_to_group(ICON_GROUP);
        self.base_mut().add_child(&target);
        if !self.animation.is_empty() {
            let player = find_animation_player(&target.clone().upcast());
            match player {
                Some(mut player) => {
                    player.play_ex().name(&self.animation).done();
                    player.seek_ex(self.animation_time).update(true).done();
                    player.pause();
                }
                None => {
                    godot_warn!("PixelSpriteIcon: the body has no AnimationPlayer");
                }
            }
        }

        let mut camera = Camera3D::new_alloc();
        camera.set_projection(ProjectionType::ORTHOGONAL);
        camera.set_keep_aspect_mode(KeepAspect::HEIGHT);
        let (yaw, pitch) = (self.yaw.to_radians(), self.pitch.to_radians());
        let back = Vector3::new(yaw.sin() * pitch.cos(), pitch.sin(), yaw.cos() * pitch.cos());
        let right = Vector3::UP.cross(back).normalized();
        let up = back.cross(right);
        let view = Basis::from_cols(right, up, back);
        camera.set_transform(Transform3D::new(view, back * 50.));
        camera.set_far(100.);
        camera.set_current(true);

        let mut light = DirectionalLight3D::new_alloc();
        // from the upper left, in front of the body
        let travel = view * Vector3::new(0.5, -1., -0.8).normalized();
        let light_back = -travel;
        let light_right = Vector3::UP.cross(light_back).try_normalized().unwrap_or(Vector3::RIGHT);
        light.set_basis(Basis::from_cols(light_right, light_back.cross(light_right), light_back));
        light.set_param(godot::classes::light_3d::Param::ENERGY, self.light_energy);

        let mut environment = Environment::new_gd();
        environment.set_background(BgMode::CLEAR_COLOR);
        environment.set_ambient_source(AmbientSource::COLOR);
        environment.set_ambient_light_color(Color::WHITE);
        environment.set_ambient_light_energy(self.ambient_energy);
        let mut world_environment = WorldEnvironment::new_alloc();
        world_environment.set_environment(&environment);

        let mut renderer = PixelSpriteRenderer::new_alloc();
        if let Some(template) = &self.renderer_settings {
            copy_settings(&template.clone().upcast(), &mut renderer.clone().upcast());
        }
        renderer.set("target_class", &StringName::default().to_variant());
        renderer.set("target_group", &StringName::from(ICON_GROUP).to_variant());
        renderer.set("hover", &false.to_variant());
        renderer.set("update_interval", &0.0f64.to_variant());
        renderer.set("view_angles", &0i32.to_variant());
        renderer.set("snap_to_pixels", &false.to_variant());
        // only its own body, never other icons' (a template searching the
        // whole scene)
        renderer.set("global_search", &false.to_variant());
        renderer.bind_mut().in_editor = true;
        self.size = size;
        self.measuring = self.pixels_per_unit <= 0.;
        self.final_ppu = if self.pixels_per_unit > 0. {
            self.pixels_per_unit * self.zoom.max(0.01)
        } else {
            MEASURE_PIXELS_PER_UNIT
        };
        renderer.set("pixels_per_unit", &self.final_ppu.to_variant());

        let mut base = self.base_mut();
        base.add_child(&camera);
        base.add_child(&light);
        base.add_child(&world_environment);
        base.add_child(&renderer);
        drop(base);
        self.target = Some(target);
        self.camera = Some(camera);
        self.renderer = Some(renderer);
    }

    fn process(&mut self, _delta: f64) {
        if self.capturing || self.image.is_some() {
            return;
        }
        // frames drawn: a window that isn't drawn (hidden, the editor in
        // the background) draws no viewports either, the icon waits
        let drawn = Engine::singleton().get_frames_drawn();
        if drawn != self.last_drawn {
            self.last_drawn = drawn;
            self.frames += 1;
        }
        if self.frames > TIMEOUT_FRAMES {
            godot_warn!("PixelSpriteIcon: the body's sprite wasn't rendered");
            self.finish(None);
            return;
        }
        if self.sprite.is_none() {
            self.sprite = self.target.as_ref().and_then(|target| {
                target
                    .get_children()
                    .iter_shared()
                    .find_map(|child| child.try_cast::<PixelSprite>().ok())
            });
            if let Some(sprite) = &mut self.sprite {
                sprite.set("outline_color", &self.outline_color.to_variant());
            }
        }
        let Some(sprite) = self.sprite.clone() else {
            return;
        };
        let (current, rect, ppu) = {
            let sprite = sprite.bind();
            (
                sprite.is_current(),
                sprite.get_sprite_rect(),
                sprite.get_sprite_pixels_per_unit(),
            )
        };
        if !current || ppu != self.final_ppu {
            return;
        }
        if self.measuring && !self.measure_scaled {
            // measured at the scale making the body about MEASURE_PIXELS
            // big: parts thinner than a pixel (a blade) vanish and wouldn't
            // count (sprite rects come from bounding boxes, too loose)
            self.measure_scaled = true;
            let longest = rect.size.x.max(rect.size.y).max(0.001);
            let wanted = (MEASURE_PIXELS / longest).clamp(8., 1024.).round();
            if (wanted - self.final_ppu).abs() > 0.5 {
                self.final_ppu = wanted;
                if let Some(renderer) = &mut self.renderer {
                    renderer.set("pixels_per_unit", &wanted.to_variant());
                }
                return;
            }
        }
        // the whole sprite in the viewport (cut to the image when captured)
        let size = Vector2i::new((rect.size.x * ppu).round() as i32, (rect.size.y * ppu).round() as i32)
            .coord_max(Vector2i::ONE);
        if self.base().get_size() != size {
            self.base_mut().set_size(size);
        }
        // camera on the sprite's rect, its pixels on the screen's
        let left = ((size.x as f32 - rect.size.x * ppu) / 2.).floor();
        let top = ((size.y as f32 - rect.size.y * ppu) / 2.).floor();
        let center_x = rect.position.x - left / ppu + size.x as f32 / (2. * ppu);
        let center_y = rect.end().y + top / ppu - size.y as f32 / (2. * ppu);
        if let Some(camera) = &mut self.camera {
            let mut transform = camera.get_transform();
            let view = transform.basis;
            transform.origin = view.col_c() * 50. + view.col_a() * center_x + view.col_b() * center_y;
            camera.set_transform(transform);
            camera.set_size(size.y as f32 / ppu);
        }
        // the sprite shows in this frame's drawing
        self.capturing = true;
        let callable = Callable::from_object_method(&self.to_gd(), "_capture");
        RenderingServer::singleton().connect_flags("frame_post_draw", &callable, ConnectFlags::ONE_SHOT);
    }
}

impl PixelSpriteIcon {
    fn create_target(&mut self) -> Option<Gd<Node3D>> {
        let body = self.body.clone();
        if let Ok(scene) = body.try_to::<Gd<PackedScene>>() {
            return scene.instantiate().and_then(|node| node.try_cast::<Node3D>().ok());
        }
        if let Ok(mut node) = body.try_to::<Gd<Node3D>>() {
            if let Some(mut parent) = node.get_parent() {
                parent.remove_child(&node);
            }
            node.set_transform(Transform3D::IDENTITY);
            return Some(node);
        }
        let meshes: Vec<Gd<Mesh>> = if let Ok(mesh) = body.try_to::<Gd<Mesh>>() {
            vec![mesh]
        } else if let Ok(array) = body.try_to::<VarArray>() {
            array
                .iter_shared()
                .filter_map(|m| m.try_to::<Gd<Mesh>>().ok())
                .collect()
        } else {
            return None;
        };
        let mut root = Node3D::new_alloc();
        root.set_name("Body");
        for mesh in meshes {
            let mut instance = MeshInstance3D::new_alloc();
            instance.set_mesh(&mesh);
            root.add_child(&instance);
        }
        Some(root)
    }

    fn finish(&mut self, image: Option<Gd<Image>>) {
        self.image = image.clone();
        self.signals().finished().emit(image.as_ref());
        self.base_mut().queue_free();
    }
}

fn find_animation_player(node: &Gd<Node>) -> Option<Gd<AnimationPlayer>> {
    for child in node.get_children().iter_shared() {
        if let Ok(player) = child.clone().try_cast::<AnimationPlayer>() {
            return Some(player);
        }
        if let Some(player) = find_animation_player(&child) {
            return Some(player);
        }
    }
    None
}

/// Copy the renderer's own stored properties (its settings).
fn copy_settings(from: &Gd<Object>, to: &mut Gd<Object>) {
    let properties = ClassDb::singleton()
        .class_get_property_list_ex("PixelSpriteRenderer")
        .no_inheritance(true)
        .done();
    for property in properties.iter_shared() {
        // PROPERTY_USAGE_STORAGE
        let usage = property.get("usage").and_then(|u| u.try_to::<i64>().ok()).unwrap_or(0);
        if usage & 2 == 0 {
            continue;
        }
        let Some(name) = property.get("name").and_then(|n| n.try_to::<StringName>().ok()) else {
            continue;
        };
        to.set(&name, &from.get(&name));
    }
}
