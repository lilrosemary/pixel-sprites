# Pixel sprites

Draws 3D bodies (characters, props) in Godot (4.8+) as lit pixel art
sprites: each body is rendered into a small sprite at a fixed resolution
and shown on a camera facing quad that is lit, shadowed and intersects
the world like the meshes would. Animations (also skinned meshes) and
camera rotation are stepped like frames of pixel art. Works with every
renderer: Forward+, Mobile and Compatibility (also on the web).

Written in Rust with [gdext](https://github.com/godot-rust/gdext). The
crate is in `rust/` (ignored by Godot through `rust/.gdignore`),
`rust/pixel_sprites.gdextension` (copied into the project) tells Godot where the
built library is. The
two shaders are Godot files next to it.

## Use in a project

1. Add this repository as a git submodule at `res://addons/pixel_sprites/`
   (`git -c protocol.file.allow=always submodule add <url> <godot project>/addons/pixel_sprites`;
   the option is needed only for a local path url), or copy it there.
2. Build the library: `cargo build` in `rust/` (the editor and debug
   exports load the debug build), `cargo build --release` for release
   exports. Other platforms need their Rust target (paths in
   `rust/pixel_sprites.gdextension`). Copy `rust/pixel_sprites.gdextension` into the project
   (e.g. to `res://`): it isn't in the addon's Godot files so that a game
   can link the crate instead (below). Android: `build_android.sh` builds both
   (arm64-v8a, Android 24+), after a one-time
   `rustup target add aarch64-linux-android`, `cargo install cargo-ndk`
   and with `ANDROID_NDK_HOME` set.
3. Add a `PixelSpriteRenderer` node to the scene and choose the bodies it
   draws: nodes of `target_class` (native class or `class_name`, also
   subclasses) or in `target_group` (default `pixel_sprite`) anywhere
   under the renderer's parent, also those added later. With
   `global_search` it looks in the whole current scene instead (e.g. for
   renderers kept together under one node).

The renderer adds a `PixelSprite` child to every target. The body is every
`MeshInstance3D` and root `CSGShape3D` under the target, except top level
nodes and nodes of `excluded_classes` (e.g. effects played on a
character). The meshes stay in the tree (they may animate) but aren't
drawn; removing the renderer draws them again. Skinned meshes are posed on
the CPU (their arrays are read once per mesh), so skeleton animations
show; so do blend shapes (the mesh instance's blend shape weights are mixed
in on the CPU too, a changed weight renders the sprite again).

### Linked into a game's own extension

A game with a Rust crate of its own can link this one instead of step 2:
one build, one library, no `pixel_sprites.gdextension` in the project.

- `Cargo.toml`: `pixel_sprites = { path = "<addon>/rust" }`, with the same `godot`
  version and `api-*` feature as this crate's.
- `.cargo/config.toml`: `[env]` `GDRUST_MAIN_EXTENSION = "<the game's
  ExtensionLibrary struct>"`, so only that one's entry point is built in.
- The game's `on_stage_init` / `on_stage_deinit` call
  `pixel_sprites::PixelSpritesExtension`'s (this also makes sure the crate is linked).

## Per sprite tint

A `PixelSprite` can blend a color over its sprite as a gradient:
`tint_color` (alpha = strength on the full side, transparent = off),
`tint_angle` (screen direction of the full side in degrees, 0 = right,
90 = up; it fades to nothing on the opposite side) and `tint_mode`
(multiply, overlay, screen, soft light, color: the tint's hue and
saturation with the body's luminosity, recoloring it keeping the shading). It's applied to the body's colors
before the renderer's color settings (saturation, levels, palette), so the
gradient bands like the rest of the sprite. To set it in a scene, put a
`PixelSprite` node under the target (the renderer takes it over instead of
adding its own), e.g. with a script picking a tint per instance.

## See-through circle

Sprites that may hide something (trees, walls; not the characters) can
fade out around it: set `PixelSprite.see_through` (e.g. on a `PixelSprite`
put in the prop's scene) and move `PixelSpriteRenderer.see_through_origin`
to a floor point under what must stay visible, e.g. every frame under the
player (cheap: only that shader parameter is set). Pixels of those sprites
higher than the origin and in front of the circle's center
(`see_through_center_height` above it) are dithered away, in sprite pixels,
within `see_through_radius` around the center on screen (world units at
its depth), down to `see_through_opacity` inside its outer
`see_through_edge` part of the radius, or by `see_through_curve` (a
`Curve`: opacity by distance from the center as a part of the radius,
both 0 to 1). Off until the
origin is first set or with radius 0.


Every property of `PixelSpriteRenderer` can be changed while running (see
the editor's help for each):

| Group | Properties |
|---|---|
| (targets) | `target_class`, `target_group`, `excluded_classes`, `hover`, `atlas_pages`, `pass_budget_ms` |
| (updates) | `update_interval` (seconds between re-renders of rotated or animated bodies), `update_stagger`, `keep_time`, `ram_cache_mb`, `ram_keep_time` |
| Rendering | `pixels_per_unit`, `view_angles` (0 = exact camera, 8 = like 8-directional sprite sheets), `snap_to_pixels`, `alpha_dither`, `depth_bias` |
| Outline | `outline_color`, `outline_width`, `outline_in_screen_pixels`, `outline_corners`, `outline_tint`, `outline_tint_shade` |
| Edges | `inner_outline`, `depth_edge`, `edge_highlight`, `normal_edge` |
| Light | `light_steps`, `light_dither`, `pixel_light`, `shadow_strength`, `light_ramp`, `self_light`, `rim_color`, `rim_direction` |
| Color | `saturation`, `color_levels`, `palette` |
| Highlight | `highlight_fill`, `highlight_rim`, `highlight_pulse`, `highlight_pulse_speed`, `highlight_whiten` |
| See Through | `see_through_radius`, `see_through_center_height`, `see_through_opacity`, `see_through_edge`, `see_through_curve` (+ `see_through_origin`, not exported) |

For stop-motion animation (a few stepped poses) use `update_interval = 0`:
every frame each sprite checks whether its body's pose changed (about
10 µs plus 0.4 µs per bone of a skinned mesh) and a pose seen before
shows in the very frame it's set (the renderer processes after other
nodes, `process_priority` 1000 unless the scene sets one); a new pose
shows a frame later, once rendered. A longer interval steps smooth
animations into frames. `view_angles`
(e.g. 8) limits the directions bodies are drawn from, which also means
fewer sprites to render and keep.

## Using the sprites

- `PixelSprite.set_highlight(color)` lights the body (e.g. a selected
  target), alpha is the strength.
- `PixelSprite.set_flash(color)` blends a flat color over the whole sprite
  (body and outline, not the sprite's own outline), alpha is the opacity,
  e.g. while the body is hurt. Shows together with the highlight.
- `PixelSprite.outline_color` / `outline_width` (1 or 2): the sprite's own
  outline, drawn around the body's outline (the renderer's) in sprite
  pixels, e.g. white around the targeted NPC. Transparent = off (default),
  alpha below 1 dithers it. Independent of the highlight (a damage flash
  shows with it) and of tint and color settings. Drawn by the quad's shader
  from the cached sprite (the sprites have room for it), so toggling it
  renders nothing again and costs nothing while off; another body in front
  covers it like the body.
- `PixelSprite.invalidate_geometry()`: call it after changing the
  target's meshes (equipment attached, meshes swapped): rescans the body
  and renders it again.
- `PixelSprite.intersect_ray(origin, direction)` picks the body by its
  pixels (outline included): distance along the camera ray or `INF`.
  Collision shapes of the body don't match the sprite, use this instead.
- `PixelSprite.hovered(hover)` is emitted when the mouse starts or stops
  hovering the sprite (the nearest one under the mouse, unless the GUI
  takes the mouse motion; off with `hover = false`).
- `PixelSpriteRenderer.get_sprite(target)`, `get_sprites()`,
  `get_hovered()`, `get_cached_sprite_count()`, `get_render_stats()`
  (time spent per kind of work, for profiling). A target can find its
  sprite through `child_entered_tree` (it's a `PixelSprite` child).

## Icons: a single sprite to an image

`PixelSpriteIcon` renders one sprite of a body to an `Image`, e.g. an
inventory icon of an equipment model, at runtime and without a level's
renderer: the body goes alone into a transparent `SubViewport` with a world
of its own (orthogonal camera, a directional light, ambient light) and a
`PixelSpriteRenderer` of its own, so it looks like the game's sprites.
It takes a few frames; `finished(image)` gives the image (RGBA8,
transparent background, null on failure), then the icon frees itself and
the body.

```gdscript
var icon := PixelSpriteIcon.render(load("res://axe_female.glb"), Vector2i(48, 48))
var image: Image = await icon.finished
texture_rect.texture = ImageTexture.create_from_image(image)

# or configured before it enters the tree
var icon := PixelSpriteIcon.new()
icon.body = model                  # PackedScene, Node3D (taken over), Mesh or [Mesh]
icon.size = Vector2i(64, 64)
icon.yaw = 30.0                    # degrees, 0 = from the front (+Z)
icon.pitch = 30.0                  # degrees down onto the body
icon.renderer_settings = $PixelSpriteRenderer   # copy a level's look
icon.animation = &"attack"         # optional pose on the body's AnimationPlayer
icon.animation_time = 0.0
add_child(icon)
var image: Image = await icon.finished
```

- `pixels_per_unit` 0 (default) fits the body into the image minus
  `padding` pixels: a first render measures it (read back, at a scale
  making its bounds about 320 pixels, so thin parts such as a blade count),
  the second is drawn at the largest whole pixels per unit that fits. The
  body is centred by its pixels.
- `zoom` multiplies the pixels per unit (fitted ones rounded down to whole
  pixels): above 1 the body is cut off at the image's edges. `offset`
  moves it from the middle in image pixels (x right, y down).
- It works in the editor too (an editor plugin's previews, icons baked by
  a tool): the addon's classes are tool classes, but renderers in edited
  scenes do nothing; only an icon's own renderer draws there. An icon waits
  for frames actually drawn (a hidden editor window draws none: call
  `RenderingServer.force_draw()` deferred meanwhile if it must not wait).
- Without `animation` the body is drawn as it is (rest pose of a model's
  skeleton); tints, materials and blend shapes are the body's own, so set
  them on the node before handing it over.
- `outline_color` (the sprite's outline), `light_energy`, `ambient_energy`.
- Each icon reads its viewport back (a GPU stall, fine for occasional
  icons): cache the images (e.g. per item and colours), don't render
  icons every frame.

## How it renders

Sprites are cached by pose (scene of the body, its meshes and materials, camera rotation relative to
it, rounded mesh transforms), shared by all bodies in that pose and kept
`keep_time` after their last use. Then their images (and shadow mesh) go
to RAM, up to `ram_cache_mb` (default 512, least recently used out first)
for `ram_keep_time` (default 120 s) after their last use: a pose seen again
is uploaded from there instead of rendered (on the GPU path at once, in
page mode copied into the open page in the next pass). 0 MB turns it off. All sprites requested in a frame are
rendered in one pass into an atlas: colors lit by white ambient light only
and data (view space normal, depth from the origin,
`pixel_sprite_data.gdshader`).

- With the RenderingDevice on the main thread (Forward+ and Mobile, default
  thread model) the sprites are copied out on the GPU into textures of
  their own and their pixels for picking downloaded asynchronously.
- Otherwise (Compatibility renderer, also on the web, or a separate render
  thread) nothing can be copied on the GPU and reading textures back stalls
  it, so sprites are rendered into atlas pages (SubViewports of 512 x 512
  pixels of colors above as many of data) they're drawn from. Passes fill
  the open page after what's already in it (a world keeping the
  background), a full page is kept while any of its sprites lives, and the
  sprites left in a closed page less than half full are copied on the GPU
  into the open one (by the page's canvas, exact), so a few long-lived
  sprites don't keep pages alive: about a page per 20-30 characters'
  poses. Freed pages' viewports are pooled. A page is read back only for
  picking (`intersect_ray`, hover), when a ray first comes near one of its
  sprites. `atlas_pages = true` uses pages with the other renderers too
  (same image). A pass fills as many pages as its setup allows within
  `pass_budget_ms` (at least one; the rest waits for the next frame), and
  sprites of bodies in view when they were requested go first: a scene's
  start renders every sprite once. `get_pending_in_view()` counts those
  not rendered yet (-1 before the renderer's first update), e.g. to keep
  a loading screen up until the first view can show.

Every rotation of a body relative to the camera is a sprite of its own
(with `view_angles = 0`): turn many copies of a prop (trees) only a few
ways.

`pixel_sprite.gdshader` draws the quad:
it writes the body's depth and light position, adds the outline, darkens
pixels behind depth edges, lightens convex edges and posterizes light and
colors. The shadow is cast by a mesh merged from the pose's meshes, so it
changes with the sprite.

The editor reloads the library when it changes (`reloadable`), so
`cargo build` while the editor runs is enough. The renderer does nothing
in the editor.

### Compatibility renderer

The Compatibility renderer computes shadow coordinates per vertex, so the
quad's per-pixel light position can't move them: there the engine is given
the quad in front of the body for shadows (the body doesn't shadow its own
sprite, shadows of the world still fall on it, a whole sprite at once
rather than per pixel). Its normalized depth is -1 to 1 and its unshaded
output isn't converted to sRGB; the shaders handle both
(`CURRENT_RENDERER`). Lighting follows the renderer's own (Compatibility
lights brighter than Forward+, as it does the meshes).
